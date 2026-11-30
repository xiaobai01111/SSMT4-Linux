"""通过进程中断保留真实资源凭据，走生产宿主的缓存盘点与原恢复入口。"""

from pathlib import Path
import json
import signal
import subprocess
import sys

from cache_game_scan import scan
from download_center_cut import syscall_cut
from download_center_host import Fixture, launch_child
from download_center_seed import environment, seed_resource_index


INDEX = 'resource/resource/sources.toml'
PACKAGE = 'resource/resource/package.toml'
PROTON = 'resource/Proton/sources.toml'
BOOTSTRAP = ('bootstrap-index.toml', 'bootstrap-package.toml')
BOOTSTRAP_PROOF = '.bootstrap-receipt.json'


def interrupt(fixture, args, boundary):
    syscall, matches = boundary
    command = [fixture.binary, *args]

    def launch(popen):
        return launch_child(popen, command, environment(fixture.home))

    # 只切断本次生产命令，之后的盘点和恢复都启动普通宿主。
    with syscall_cut(syscall, matches, launch) as (child, reached):
        reached()
        child.kill()
        assert child.wait(timeout=5) == -signal.SIGKILL


def interrupt_bootstrap(fixture, first_candidate):
    seed_resource_index(fixture.home)
    interrupt(fixture, ['storage-bootstrap'],
              ('unlinkat', lambda call: call.path_at(0, 1) == first_candidate))


def helper(fixture, *args):
    # 生产诊断走标准错误，只有标准输出中的正式回执可用于验证恢复结果。
    run = subprocess.run([fixture.binary, *args], cwd=fixture.home, env=environment(fixture.home),
                         check=True, capture_output=True, timeout=15)
    return json.loads(run.stdout)


def resource_rows(fixture):
    with fixture.host() as host:
        rows = scan(host)
    # 活动根的文件和缓存凭据有不同的业务生命周期。
    active_names = {Path(name).name for name in (INDEX, PACKAGE, PROTON)}
    assert active_names.isdisjoint(item['name'] for item in rows), rows
    owned = [item for item in rows if item['source'] == 'resource_updater']
    assert all(item['taskId'] is None for item in owned), owned
    by_name = {item['name']: item for item in owned}
    assert len(by_name) == len(owned), owned
    return by_name


def finished_bootstrap(fixture):
    cache = fixture.root / 'cache/resource'
    candidates = [cache / name for name in BOOTSTRAP]
    interrupt_bootstrap(fixture, candidates[0])
    # 第一次解绑尚未执行，但 ready 已经提交，两份正式文件均已到位。
    assert fixture.query('SELECT phase FROM resource_ledger WHERE id=1') == ('ready',)
    before = [(fixture.root / path).read_bytes() for path in (INDEX, PACKAGE)]
    assert [path.read_bytes() for path in candidates] == before
    proof = cache / BOOTSTRAP_PROOF
    evidence = proof.read_bytes()

    rows = resource_rows(fixture)
    for name in BOOTSTRAP:
        row = rows[name]
        assert row['state'] == 'Retained' and row['selectable'], row
    # 初始化回执用于绑定两份候选，在原引导收尾前不能当成独立残件。
    owner = rows[BOOTSTRAP_PROOF]
    assert owner['state'] == 'InUse' and not owner['selectable'], owner
    # 盘点本身须留下候选，原引导仅清理完成态残件，保持正式文件原值。
    assert [path.read_bytes() for path in candidates] == before and proof.read_bytes() == evidence
    restored = helper(fixture, 'storage-bootstrap')
    assert 'resourceMissing' not in restored, restored
    assert not any(path.exists() for path in [*candidates, proof])
    assert [(fixture.root / path).read_bytes() for path in (INDEX, PACKAGE)] == before
    assert not resource_rows(fixture)


def unfinished_publication(fixture, repository, commit):
    active = fixture.root / PROTON
    ledger = fixture.root / PACKAGE
    record = fixture.root / 'cache/resource/publication.json'
    previous = ledger.read_bytes()
    replacement = (repository / 'Proton/sources.toml').read_bytes()
    command = ['resource-update', 'local-git', repository, commit]

    def manifest_replaced(call):
        # 活动文件已经改名，但父目录还在同步，发布日志第一个阶段仍有效。
        return call.fd_path(0) == active.parent and active.read_bytes() == replacement

    interrupt(fixture, command, ('fsync', manifest_replaced))
    before = record.read_bytes()
    assert json.loads(before)['phase'] == 'prepared'
    assert active.read_bytes() == replacement and ledger.read_bytes() == previous
    row = resource_rows(fixture)['publication.json']
    assert row['state'] == 'RecoveryRequired' and not row['selectable'], row
    # 扫描不能主动回放日志或推进账本，恢复仍由原资源命令完成。
    assert record.read_bytes() == before and ledger.read_bytes() == previous
    helper(fixture, *command)
    # 在独立进程重开，确认复用了中断的子项并完成原提交的总索引。
    status = helper(fixture, 'resource-update', 'status')
    assert status['resources']['Proton'] == status['resources']['resource'] == 100, status
    assert not record.exists() and active.read_bytes() == replacement
    assert not resource_rows(fixture)


if __name__ == '__main__':
    binary, home, repository = (Path(arg).resolve() for arg in sys.argv[1:4])
    # 临时 HOME 与 Git 提交由 Rust 夹具分配。资源场景只需要 Unix 套接字。
    (home / '.tmp').mkdir(mode=0o700)
    fixture = Fixture(binary, home, home / 'unused-http')
    finished_bootstrap(fixture)
    unfinished_publication(fixture, repository, sys.argv[4])
