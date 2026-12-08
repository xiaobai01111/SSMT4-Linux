"""安装发布前的真实存储租约不能让已确认的启动配置恢复先提交。"""
from dataclasses import replace
import json

from game.cases import before_publication, installed
from game.recovery_concurrency import assert_busy, initialize, native, profile_plan
from game.seed import ART, ENTRY, FOLDER, GAME, TREE, seed

PROFILE = 'SELECT profile FROM game_launch_profiles WHERE game_id=?'
COMMIT = 'SELECT token FROM metadata_recovery_commit'
INSTALL_COUNTS = "SELECT (SELECT count(*) FROM game_installations), (SELECT count(*) FROM install_history WHERE kind='game')"


def requests(fx):
    # 响应可能已交给客户端、但服务端还没写结束事件；这里只比较真实请求。
    lines = (fx.http / 'requests.jsonl').read_bytes().split(b'\n')[:-1]
    return [r for line in lines if (r := json.loads(line))['event'] == 'request']


def assert_unpublished(fx, job, confirmed):
    candidate = fx.folder(job) / 'candidate'
    dest = fx.root / 'Game' / job
    inode = candidate.stat().st_ino
    traffic = requests(fx)
    assert any(r['method'] == 'GET' for r in traffic), traffic
    assert_busy(fx)
    # 主库登记、历史与保全目录都不能先于真正的候选发布出现。
    assert not dest.exists() and not dest.is_symlink()
    assert fx.game(job)['phase'] == 'publishing' and fx.query(INSTALL_COUNTS) == (0, 0)
    assert candidate.stat().st_ino == inode and (candidate / FOLDER / ENTRY).read_bytes() == TREE[ENTRY]
    assert fx.query(PROFILE, (GAME,)) == confirmed and fx.query(COMMIT) is None
    assert not list(fx.database.parent.glob('.ssmt4-recovery-*'))
    return inode, traffic


def settle_recovery(fx, confirmed, dest):
    config = fx.database.parent
    marker = dest / '.ssmt4-game.json'
    registration = marker.read_bytes()

    applied = native(fx, 'ui-metadata', 'apply')
    receipt = applied['planProgress']
    assert not applied['pending'] and receipt['phase'] == 'settled' and receipt['settledAt'], receipt
    assert receipt['items'] == [{'kind': 'game_launch_profiles', 'key': GAME, 'verified': True}], receipt
    restored = fx.query(PROFILE, (GAME,))
    assert json.loads(restored[0]) == {'info': {'displayName': 'trusted'}}
    token = fx.query(COMMIT)
    assert token and token[0]
    # 通过备份配置独立读取业务行，不能用回执中的成功标志代替原库内容。
    backup_dir, = config.glob('.ssmt4-recovery-*')
    assert replace(fx, config=backup_dir / 'original').query(PROFILE, (GAME,)) == confirmed

    # 重放回执不能再次备份、签发提交标识或修改已发布的安装标记。
    replay = native(fx, 'ui-metadata', 'apply')
    assert not replay['pending'] and replay['planProgress'] == receipt
    assert fx.query(COMMIT) == token and fx.query(PROFILE, (GAME,)) == restored
    assert list(config.glob('.ssmt4-recovery-*')) == [backup_dir]
    assert marker.read_bytes() == registration


def run(fx):
    seed(fx)
    initialize(fx)
    queued = profile_plan(fx)['planProgress']
    confirmed = fx.query(PROFILE, (GAME,))
    art = fx.root / 'resource/Game' / FOLDER / 'art.png'
    # 配图不属于启动配置恢复，发布和应用计划都不应换掉这个资源。
    art_inode = art.stat().st_ino
    with before_publication(fx) as job:
        inode, traffic = assert_unpublished(fx, job, confirmed)
    dest = fx.root / 'Game' / job

    def assert_install():
        installed(fx, job, TREE)
        # 只允许登记原候选，同样的文件内容不代表没有重新下载或发布。
        assert dest.stat().st_ino == inode and fx.query(INSTALL_COUNTS) == (1, 1)
        assert art.stat().st_ino == art_inode and art.read_bytes() == ART
        assert requests(fx) == traffic

    # 重开下载宿主只重放原任务，不替用户执行元数据计划。
    with fx.host() as host:
        host.phase(job, 'complete')
    assert_install()
    status = native(fx, 'ui-metadata', 'status')
    assert status['pending'] and status['planProgress'] == queued
    assert fx.query(PROFILE, (GAME,)) == confirmed and fx.query(COMMIT) is None
    settle_recovery(fx, confirmed, dest)
    assert_install()
