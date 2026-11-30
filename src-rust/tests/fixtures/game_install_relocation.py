"""同一项实际安装先阻止迁移，结算后随主根迁移；偏好设置不能重定向游戏目录。"""

import json
import os
import subprocess

from download_center_host import until
from download_center_seed import environment
from game_install_maintenance import manage
from game_install_seed import ENTRY, FOLDER, GAME, seed


def storage(fx, args):
    reply = subprocess.run([fx.binary, *args], env=environment(fx.home), cwd=fx.home, stdout=subprocess.PIPE,
                           stderr=subprocess.PIPE, timeout=15, check=True)
    return json.loads(reply.stdout)


def seed_log(root, job):
    # 已有的私有容器日志留在固定位置，主数据移动不复制正文。
    logs = root / 'logs' / 'Game'
    logs.mkdir(mode=0o700, parents=True)
    task = logs / job
    task.mkdir(mode=0o700)
    output = task / 'container.log'
    output.write_bytes(b'umu diagnostics')
    output.chmod(0o600)


def relocation(fx):
    tree = seed(fx, gate=True)
    with fx.host() as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='tree')['jobId']
        until((fx.http / 'body.reached').exists)
        host.value('pause', jobId=job)
        host.phase(job, 'paused')
    dest = fx.home / '新 卷'
    dest.mkdir(mode=0o700, exist_ok=False)
    storage(fx, ['ui-storage', 'set', 'data', dest])
    # 宿主已退出；此时真正阻止复制的是未结的父任务，不是仍存活的进程锁。
    blocked = storage(fx, ['storage-bootstrap'])
    assert blocked['active']['data'] == str(fx.root) and job in blocked['error'], blocked
    assert list(dest.iterdir()) == []
    (fx.http / 'body.release').touch()
    with fx.host() as host:
        host.value('resume', jobId=job)
        host.phase(job, 'complete')
    # Wine 的 G: 链接目标必须使用相对路径。复制链接本身，不沿它遍历受管树。
    base = fx.root / 'Game' / job
    dos = base / 'Prefix/dosdevices'
    dos.mkdir(mode=0o700, exist_ok=False)
    # 同形名称在游戏子树中只是普通资源，不能被迁移工具识别成旧卷备份。
    nested = base / FOLDER / '.ssmt4-backup-10-20-0-pack'
    nested.mkdir(mode=0o700, exist_ok=False)
    (nested / 'index').write_bytes(b'keep')
    (dos / 'g:').symlink_to('../..')
    seed_log(fx.root, job)
    moved = storage(fx, ['storage-bootstrap'])
    assert moved['active']['data'] == str(dest) and not moved['error'], moved
    check_new_volume(fx, (job, dest), tree)


def check_new_volume(fx, location, tree):
    job, dest = location
    with fx.host() as host:
        # 已迁移的 inode 非原卷身份；重新从正式登记和目录收据决定位置信息。
        status = host.value('gameStatus', gameId=GAME)
        logs = fx.root / 'logs/Game' / job
        assert status['containerLogs'] == {'available': True, 'directory': str(logs)}, status
        assert (logs / 'container.log').read_bytes() == b'umu diagnostics'
        assert not (dest / 'logs').exists()
        state = status['installed']
        assert state['online'] and state['jobId'] == job
        assert state['gameDir'] == str(dest / 'Game' / job / FOLDER), state
        assert (dest / 'Game' / job / FOLDER / '.ssmt4-backup-10-20-0-pack/index').read_bytes() == b'keep'
    # 新根与旧备份是不同 inode 的副本；改动新卷不能破坏旧盘。
    prefix = dest / 'Game' / job / 'Prefix'
    assert os.readlink(prefix / 'dosdevices/g:') == '../..'
    # 穿过相对盘符读取才证明它仍指向本任务，而不是已成为备份的旧主根。
    entry = prefix / 'dosdevices/g:' / FOLDER / ENTRY
    assert entry.read_bytes() == tree[ENTRY]
    (backup,) = (fx.root / 'locations').glob('.ssmt4-backup-*-.SSMT4-Linux')
    assert not list(fx.home.glob('.ssmt4-backup-*'))
    original = backup / 'Game' / job / FOLDER / ENTRY
    assert original.read_bytes() == tree[ENTRY] and not original.samefile(entry)
    uninstall_copy(fx, job, dest / 'Game' / job / FOLDER)
    assert original.read_bytes() == tree[ENTRY] and prefix.is_dir()


def uninstall_copy(fx, job, game):
    # 暂存迁移副本并在同一名称放置普通外来目录；父收据正确也不能签发删除权限。
    actual = game.rename(game.with_name('verified-copy'))
    game.mkdir(mode=0o700)
    sentinel = game / 'keep'
    sentinel.write_bytes(b'foreign')
    with fx.host() as host:
        denied = manage(host, job, 'uninstallGame')
        assert denied['phase'] == 'failed', denied
        assert sentinel.read_bytes() == b'foreign'
        # 只有把原始副本还原到登记位置，重试才可清理新卷，不触及旧卷或外来目录。
        moved = game.rename(game.with_name('foreign'))
        restored = actual.rename(game)
        assert restored == game and manage(host, job, 'uninstallGame')['phase'] == 'complete'
        assert not game.exists() and (moved / 'keep').read_bytes() == b'foreign'
