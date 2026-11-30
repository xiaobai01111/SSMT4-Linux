"""从独立生产宿主观察启动清理，给恢复流程保留真实业务锁和存储屏障。"""

from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path
from tempfile import TemporaryDirectory
from time import sleep
import sys

import game_install_seed as game
from cache_auto_clean import contents, prepared, verify_idle
from cache_cleanup_restart import LoggedFixture
from cache_game_scan import PARTS, durable_plan
from cache_resource_scan import INDEX, PACKAGE, helper
from download_center_host import Fixture, serving, until
from download_center_recovery import exclusive_dir
from game_install_cases import installed


def policy(enabled=True, startup=True):
    return dict(enabled=enabled, onStartup=startup, limitGiB=0, retentionDays=0)


@dataclass
class Archive:
    fixture: Fixture
    job: str
    parts: dict
    plan: bytes

    @classmethod
    def staged(cls, fixture, active):
        game.seed(fixture)
        job = prepared(fixture, active)
        folder = fixture.folder(job)
        # 先以默认禁用策略完整发布，再保存下一宿主的设置。真实分卷在新进程之前已落盘。
        parts = contents(folder / '游戏资源/媒体' / name for name in PARTS)
        return cls(fixture, job, parts, durable_plan(fixture, job))

    def retained(self):
        assert contents(self.parts) == self.parts
        assert durable_plan(self.fixture, self.job) == self.plan

    def released(self, fixture):
        # 正式安装及恢复凭据独立核对，不能把整项游戏从库移走当成清理成功。
        assert all(not part.exists() and not part.is_symlink() for part in self.parts)
        assert durable_plan(fixture, self.job) == self.plan
        installed(fixture, self.job, game.TREE)


def ready(host):
    status = until(lambda: host.value('cacheAutoStatus'), lambda state: state['phase'] in ('complete', 'failed'))
    assert status['phase'] == 'complete' and 'startup' in status['triggers'], status
    assert status['scanId'], status
    # 用启动回执的快照确认释放结果，整个场景不调用手动扫描或清理。
    # 零分配的安全条目不会超过空间配额；下面还会逐一核对本次应删除的分卷。
    summary = host.value('cacheSummary', scanId=status['scanId'])
    assert summary['capacity']['limit'] == '0' and summary['safe'] == '0', summary


def staying(host, archive, phase):
    # 界面可用先于恢复完成，跨过一个轮询和安静窗口仍可读取策略且不触碰缓存。
    assert host.value('cachePolicy')['active'] == policy()
    sleep(1)
    state = host.value('cacheAutoStatus')
    assert state['enabled'] and state['phase'] == phase and 'startup' in state['triggers'], state
    assert state['scanId'] is None, state
    if phase == 'idle':
        # 正常等待恢复时没有当轮可诊断的失败。
        assert state['operationId'] is None, state
    archive.retained()
    return state


def switches(fixture):
    first, second = policy(False, True), policy(True, False)
    archive = Archive.staged(fixture, first)
    with fixture.host() as host:
        assert host.value('cachePolicy')['active'] == first
        sleep(1)
        verify_idle(host, False)
        archive.retained()
        # 同一份分卷经过两个会话，逐个只开启一个条件也不能排队启动清理。
        written = host.value('cacheSavePolicy', policy=second)
        assert written['saved'] == second and written['active'] == first, written
    with fixture.host() as host:
        assert host.value('cachePolicy')['active'] == second
        sleep(1)
        verify_idle(host, True)
        archive.retained()
    installed(fixture, archive.job, game.TREE)


def component(fixture):
    archive = Archive.staged(fixture, policy())
    published = fixture.root / 'Proton'
    legacy = fixture.root / 'proton/legacy'
    legacy.mkdir(mode=0o700, parents=True)
    receipt = '.ssmt4-proton.toml'
    metadata = 'id="legacy"\nversion="old"\nfamily="Retired"\n'
    # 按合法旧版安装收据准备恢复现场，迁移后应保留同一棵旧安装树的 inode。
    assert (legacy / receipt).write_text(metadata) == len(metadata)
    original = legacy.stat()
    target = published / 'Retired/old'
    with ExitStack() as alive:
        # Python 与业务宿主是不同进程，目录锁与真实 Library::lock 争同一 inode。
        with exclusive_dir(published):
            host = alive.enter_context(fixture.host())
            staying(host, archive, 'idle')
            assert legacy.is_dir() and not target.exists()
        # 释放类别锁后保持同一个 socket 活着，等待实际旧库恢复和启动清理。
        until(target.is_dir)
        recovered = target.stat()
        assert (original.st_dev, original.st_ino) == (recovered.st_dev, recovered.st_ino)
        assert (target / receipt).read_text() == metadata and not legacy.exists()
        ready(host)
        # 查数据库验证真实登记，不再调用会独立重放旧库的组件命令。
        registration = fixture.query('SELECT family_dir,version_dir FROM managed_installations WHERE kind=? AND release_id=?',
                                     ('proton', 'legacy'))
        assert registration == ('Retired', 'old'), registration
        archive.released(fixture)


def resource(fixture):
    archive = Archive.staged(fixture, policy())
    active = contents(fixture.root / path for path in (INDEX, PACKAGE))
    with ExitStack() as alive:
        # 资源发布和恢复首先持有正式资源根的排他锁，用同一把锁制造真实繁忙态。
        with exclusive_dir(fixture.root / 'resource'):
            host = alive.enter_context(fixture.host())
            staying(host, archive, 'idle')
            assert contents(active) == active
        ready(host)
        archive.released(fixture)
        # 自动完成后正式账本仍保持有效，原资源接口亦能解析活动版本。
        assert contents(active) == active
        metadata = helper(fixture, 'resource-update', 'status')
        assert 'resource' in metadata['resources'], metadata


MIGRATION_SENTINEL = b'user configuration directory content'


def block_migration(fixture, archive, planned):
    request = helper(fixture, 'ui-storage', 'set', 'config', planned)
    assert request['pending'] and request['next']['config'] == str(planned), request
    # 有完整计划但还未执行，不允许空闲宿主先进入磁盘清理。
    with fixture.host() as host:
        blocked = staying(host, archive, 'failed')
        assert '迁移' in blocked['issue'], blocked
        assert blocked['operationId'], blocked
        assert host.value('cacheAutoStatus')['operationId'] == blocked['operationId'], blocked
        assert fixture.events(blocked['operationId']).count('automatic_failed') == 1, blocked
    collision = planned / 'existing'
    assert collision.write_bytes(MIGRATION_SENTINEL) == len(MIGRATION_SENTINEL)
    # 计划保存后放入文件，使用真实迁移命令产生不可覆盖的目标冲突。
    failed = helper(fixture, 'storage-bootstrap')
    assert failed['pending'] and '非空' in failed['error'], failed
    with fixture.host() as host:
        blocked = staying(host, archive, 'failed')
        assert failed['error'] in blocked['issue'], blocked
        assert blocked['operationId'], blocked
    return collision


def migration(fixture):
    archive = Archive.staged(fixture, policy())
    planned = fixture.home / 'planned-config'
    planned.mkdir(mode=0o700)
    collision = block_migration(fixture, archive, planned)
    recovered_file = collision.rename(fixture.home / 'kept-config')
    # 原业务重试消除持久迁移阻塞。到达新配置目录后才重新启动清理宿主。
    moved = helper(fixture, 'storage-bootstrap')
    assert moved['active']['config'] == str(planned), moved
    assert not moved['pending'] and not moved['error'], moved
    assert recovered_file.read_bytes() == MIGRATION_SENTINEL
    # 此场景只迁移配置；缓存仍在原根，SQL 回读必须使用已激活的新配置目录。
    fixture.config = planned
    with fixture.host() as host:
        ready(host)
        archive.released(fixture)


def isolated(binary, exercise):
    # 每个阻塞场景有独立的 HOME；一组解除后删除的分卷不能被下一组借来断言。
    with TemporaryDirectory(prefix='cache-startup-') as temp:
        base = Path(temp)
        with TemporaryDirectory(prefix='http-', dir=base) as http, serving(Path(http)):
            exercise(LoggedFixture(binary, base / 'home', Path(http)))


if __name__ == '__main__':
    executable = Path(sys.argv[1]).resolve()
    for scenario in (switches, component, resource, migration):
        isolated(executable, scenario)
