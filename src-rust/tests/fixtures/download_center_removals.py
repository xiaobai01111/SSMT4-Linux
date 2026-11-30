"""在真实卸载的文件系统或最终登记事务中强杀进程，再用普通 CLI 和宿主重放。"""

from dataclasses import dataclass
from pathlib import Path

import json
import os
import signal

from download_center_assets import default_asset
from download_center_cut import syscall_cut
from download_center_host import until
from download_center_packages import helper, target
from download_center_seed import environment

ASSET = default_asset('proton.ready')
EVENTS = ('renamed', 'detached', 'cleaned')
RECEIPT = '.ssmt4-proton.toml'


@dataclass(frozen=True)
class Installed:
    # 强杀前从同一份已安装版本采样；恢复后的登记与文件都必须对照这份原始快照。
    actual: Path
    inode: int
    row: tuple
    entries: dict


def kill_at_delete(fx):
    # BEFORE DELETE 同步回调会等待父进程；标志是握手而不是轮询文件删除的瞬时窗口。
    event = f"BEFORE DELETE ON managed_installations WHEN OLD.kind='{ASSET.kind}' AND OLD.release_id='{ASSET.id}'"
    with fx.trigger(event), fx.probe(remove=ASSET.id) as child:
        try:
            reached = fx.home / 'checkpoint.reached'
            until(lambda: reached.exists() or child.poll() is not None)
            assert reached.exists(), ('未到达最终删除登记事务', child.returncode)
        finally:
            child.kill()
        assert child.wait(timeout=5) == -signal.SIGKILL


def kill_at_filesystem(fx, case, installed):
    actual = installed.actual
    entries = len(installed.entries)

    def in_stage(directory):
        return directory.parent == actual.parent and directory.name.startswith('.remove-')

    def before_sync(call):
        # 必须是改名后的隔离目录同步，不是 reserve 时空隔离目录的第一次同步。
        stage = call.fd_path(0)
        return in_stage(stage) and (stage / 'removed').is_dir()

    def during_unlink(call):
        # 不假定 readdir 顺序：内核已删掉一个真实条目，但尚未执行下一次 unlinkat。
        moved = call.fd_path(0)
        return moved.name == 'removed' and in_stage(moved.parent) and len(list(moved.iterdir())) < entries

    def launch(popen):
        return popen([fx.binary, 'ui-' + ASSET.kind, 'remove', ASSET.id], cwd=fx.home, env=environment(fx.home))

    name, matches = ('fsync', before_sync) if case == 'renamed' else ('unlinkat', during_unlink)
    with syscall_cut(name, matches, launch) as (child, wait):
        wait()
        child.kill()
        assert child.wait(timeout=5) == -signal.SIGKILL


def registration(fx):
    # SQL 只观察永久登记；未提交的 DELETE 与失败的恢复都必须保留原记录。
    sql = 'SELECT install_job,family_dir,version_dir FROM managed_installations WHERE kind=? AND release_id=?'
    return fx.query(sql, (ASSET.kind, ASSET.id))


def tree(directory):
    # 此归档是平铺布局，含软链接。lstat 不跟随链接，也不受读取导致的 atime 变化影响。
    result = {}
    for entry in directory.iterdir():
        stat = entry.lstat()
        result[entry.name] = (stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns)
    return result


def journal(fx):
    return fx.root / 'cache' / f'{ASSET.kind}-installation.json'


def identity(device, inode):
    # 两个大端 u64；用真实 stat 核对日志，不能让日志自己证明自己。
    return device.to_bytes(8, 'big') + inode.to_bytes(8, 'big')


def check_intent(fx, case, installed):
    intent = json.loads(journal(fx).read_bytes())
    row = intent['row']
    # 三个切点共享终态安装表；是否已授权无收据清理只能由持久化意图区分。
    assert intent['kind'] == ASSET.kind and row['id'] == ASSET.id and row['state'] == 'removing'
    assert row['detached'] is (case != 'renamed')
    assert bytes(row['object_id']) == identity(installed.actual.parent.stat().st_dev, installed.inode)
    assert len(row['staging_id']) == 16 and row['staging_id'] != row['object_id']
    token = row['remove_token']
    assert token.startswith('.remove-') and '/' not in token
    return row


def reject_replacement(fx, actual, row):
    # local 也会尝试重放；失败后登记、日志和用户文件都须原样保留。
    intent = json.loads(journal(fx).read_bytes())
    result = helper(fx, (ASSET.kind, 'remove', ASSET.id), check=False)
    assert result.returncode != 0 and result.stderr and registration(fx) == row
    listing = json.loads(helper(fx, (ASSET.kind, 'local')).stdout)
    assert listing['warnings'] and not any(v['id'] == ASSET.id for v in listing['versions'])
    assert registration(fx) == row and (actual / 'keep').read_bytes() == b'untouched'
    assert json.loads(journal(fx).read_bytes()) == intent


def replace_detached(fx, installed, moved):
    actual = installed.actual
    # 真实清理顺序不保证收据先消失；补上缺收据的最坏情况，凭磁盘日志而非收据续删。
    (moved / RECEIPT).unlink(missing_ok=True)
    remaining = tree(moved)
    assert remaining
    actual.mkdir(mode=0o700)
    (actual / 'keep').write_bytes(b'untouched')
    reject_replacement(fx, actual, installed.row)
    assert tree(moved) == remaining
    # 仅用户有权移走替代物；重试卸载不能越过它继续删除隔离树。
    saved = actual.rename(fx.home / 'user-version')
    assert json.loads(helper(fx, (ASSET.kind, 'remove', ASSET.id)).stdout) is None
    assert (saved / 'keep').read_bytes() == b'untouched'


def inspect_crash(fx, case, installed):
    actual = installed.actual
    assert registration(fx) == installed.row and not os.path.lexists(actual)
    proof = check_intent(fx, case, installed)
    stages = list(actual.parent.glob('.remove-*'))
    if case == 'cleaned':
        # 两个所有权对象均已消失，此时重新占用版本名也不能被当作旧安装删除。
        assert not stages
        actual.symlink_to('unrelated', target_is_directory=True)
        reject_replacement(fx, actual, installed.row)
        assert actual.is_symlink()
        actual.unlink()
        return
    # 不从日志直接构造隔离路径；先枚举真实家族目录，再核对其中唯一对象的名字及身份。
    stage, = stages
    stat = stage.stat()
    assert stage.name == proof['remove_token'] and bytes(proof['staging_id']) == identity(stat.st_dev, stat.st_ino)
    moved = stage / 'removed'
    assert moved.stat().st_ino == installed.inode
    observed = tree(moved)
    original = installed.entries
    if case == 'renamed':
        assert observed == original
    else:
        assert len(observed) == len(original) - 1 and observed.items() <= original.items()
        replace_detached(fx, installed, moved)


def uninstall_cut(fx, case):
    assert case in EVENTS
    with fx.host() as host:
        job = host.enqueue(ASSET.id)
        host.phase(job, 'complete')
        inode = fx.installed(ASSET.id, job)
    actual = target(fx, ASSET)
    sibling = actual.parent / 'unrelated'
    # 同一家族中没有登记的手工目录也必须保留；不能按整个家族清理。
    sibling.mkdir(mode=0o700)
    (sibling / 'keep').write_bytes(b'untouched')
    before = fx.requests(ASSET.id), fx.unpacked()
    row = registration(fx)
    assert row == (int(job), actual.parent.name, actual.name)
    original = tree(actual)
    assert RECEIPT in original
    installed = Installed(actual, inode, row, original)
    if case == 'cleaned':
        kill_at_delete(fx)
    else:
        kill_at_filesystem(fx, case, installed)
    inspect_crash(fx, case, installed)
    # 启动未装探针的真实宿主；恢复既不下载也不丢历史，更不会顺便删除整个家族。
    with fx.host() as host:
        assert host.phase(job, 'complete')['releaseId'] == ASSET.id
        assert ASSET.id not in fx.local(ASSET.kind)
    assert registration(fx) is None and not list(actual.parent.glob('.remove-*'))
    assert not os.path.lexists(journal(fx))
    assert not os.path.lexists(actual) and (sibling / 'keep').read_bytes() == b'untouched'
    assert before == (fx.requests(ASSET.id), fx.unpacked())
