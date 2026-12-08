"""外部更新按冻结目标验收；所有挂载替身、断线、HTTP 流量与正文都在临时 HOME 内。"""

from pathlib import Path
import fcntl

from support.host import until
from game.directory_import import bind, launcher_fixture
from game.failures import damaged
from game.relocation import storage
from game.seed import ENTRY, FOLDER, GAME, TREE, release_path, seed
from game.update_sophon import frame, release_with_blocks

CHECK = 'checkGameDirectoryUpdate'
APPLY = 'applyGameDirectoryUpdate'
PAGE = 'gameDirectoryUpdateFiles'


def body(fx, entry):
    # 入口在两层子目录中，正文位置故意不含游戏 ID 或资源文件夹名。
    root = fx.home / '已有游戏 库' / '自选正文'
    (root / ENTRY).parent.mkdir(parents=True)
    (root / ENTRY).write_bytes(entry)
    (root / 'save.dat').write_bytes(b'not in target')
    return root


def status(host, game=GAME):
    return host.value('gameStatus', gameId=game)['externalUpdate']


def phase(host, *phases, game=GAME):
    # 异步失败立即报出宿主诊断，不把超时当成预期的失败结果。
    terminal = {*phases, 'failed', 'interrupted'}
    row = until(lambda: status(host, game), lambda r: r and r['phase'] in terminal)
    assert row['phase'] in phases, row
    assert 'progress' not in row, row  # 终态和重开后的中断不能重放旧工人的活动样本。
    return row


def check(host, key, quality='tree'):
    host.value(CHECK, **key, quality=quality)
    return phase(host, 'ready', 'complete', game=key['gameId'])


def selection(host, root):
    imported = bind(host, root)
    return {'gameId': GAME, 'jobId': imported['jobId']}


def preview(host, key, expected_release):
    quality, version = expected_release
    # 从公开分页 API 取得确认清单，不直接读宿主保留的本地预像。
    row = check(host, key, quality)
    assert row['quality'] == quality and row['version'] == version, row
    attempt = {**key, 'token': row['token']}
    files = host.value(PAGE, **attempt, offset=0)
    changes = {item['path']: item['kind'] for item in files['items']}
    assert files['total'] == row['added'] + row['replaced'] == len(changes), row
    return attempt, changes, row['downloadBytes']


def assert_updated(host, subject, files):
    key, root = subject
    phase(host, 'complete', game=key['gameId'])
    for name, expected in files.items():
        assert (root / name).read_bytes() == expected, name
    assert (root / 'save.dat').read_bytes() == b'not in target'
    state = host.value('gameStatus', gameId=key['gameId'])
    assert state['installed'] is None and state['imported']['jobId'] == key['jobId']
    assert Path(state['imported']['prefix']).is_dir()
    assert state['imported']['root'] == str(root)


def file_update(fx):
    seed(fx)
    root = body(fx, b'old player patch')
    keep = '媒体/setup.exe'
    (root / keep).parent.mkdir(mode=0o700)
    (root / keep).write_bytes(TREE[keep])
    # 检查 inode 和网络记录：即使字节相同，也不能先重下载再覆盖。
    original = (root / keep).stat().st_ino
    with fx.host() as host:
        key = selection(host, root)
        attempt, changes, size = preview(host, key, ('tree', '1.0'))
        assert changes == {ENTRY: 'replace', '媒体/CursorHi@1.25x.png': 'add', '空 文件.txt': 'add'}
        assert size == sum(len(TREE[name]) for name in changes)
        # 预览不读下载服务，也不写新文件；所有正文写入必须有这次确认。
        assert not fx.requests('asset0', method='GET') and not (root / '空 文件.txt').exists()
        assert (root / ENTRY).read_bytes() == b'old player patch'
        host.value(APPLY, **attempt)
        assert_updated(host, (key, root), TREE)
        assert (root / keep).stat().st_ino == original and not fx.requests('asset1', method='GET')
        nothing = check(host, key)
        assert nothing['phase'] == 'complete', nothing
        assert nothing['added'] == nothing['replaced'] == nothing['downloadBytes'] == 0
        assert fx.query('SELECT count(*) FROM game_installations') == (0,)


def sophon_update(fx):
    seed(fx, wizard=release_with_blocks)
    root = body(fx, b'current entry')
    data = b'one download, two outputs'
    with fx.host() as host:
        expected = {'Data/a.bin': data, 'Voice/b.bin': data}
        key = selection(host, root)
        attempt, changes, size = preview(host, key, ('blocks', '1.0'))
        assert changes == dict.fromkeys(expected, 'add')
        # 索引覆盖正文与选定语音；相同压缩块只计一次流量。
        assert size == len(frame(data))
        host.value(APPLY, **attempt)
        # 验证两个输出的实际字节，不能只根据合并后的网络用量宣布更新成功。
        assert_updated(host, (key, root), {**expected, ENTRY: b'current entry'})
        assert not fx.requests('asset6', method='GET') and fx.requests('asset7', method='GET')


def refuse(host, operation, fields):
    assert 'value' not in host.reply(operation, **fields), operation


def conflict(host, attempt):
    # 同步拒绝和异步报告冲突都不许可覆盖；若排入队列，则必须看到未成功的终态。
    if 'value' in host.reply(APPLY, **attempt):
        phase(host, 'failed', 'interrupted')


def conflicts(fx):
    seed(fx)
    root = body(fx, b'old build')
    with fx.host() as host:
        key = selection(host, root)
        first = check(host, key)
        attempt, _, _ = preview(host, key, ('tree', '1.0'))
        # 同一任务的第二次检查也必须换代，不能用旧令牌写入新选择。
        refuse(host, APPLY, {**key, 'token': first['token']})
        # 两个都是真实的普通文件，不通过符号链接触发更简单的拒绝路径。
        (root / ENTRY).write_bytes(b'edit after preview')
        conflict(host, attempt)
        assert (root / ENTRY).read_bytes() == b'edit after preview'
        attempt, _, _ = preview(host, key, ('tree', '1.0'))
        detached = root.rename(root.with_name('原盘脱离'))
        # 在同路径放一份空替身，确保宿主依据目录身份而不是字符串发布。
        root.mkdir(mode=0o700)
        conflict(host, attempt)
        assert not list(root.iterdir())
        assert (detached / ENTRY).read_bytes() == b'edit after preview'
        root.rmdir()
        root = detached.rename(root)
        with (fx.root / 'Game' / ('.use-' + GAME)).open(mode='r+') as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            conflict(host, attempt)
        host.value('forgetGameDirectory', **key)
        launcher_fixture(fx)
        publisher = selection(host, root)
        # 独立入口与 C: 启动器即使共用一个游戏 ID，也不能用首装清单越权更新。
        if 'value' in host.reply(CHECK, **publisher, quality='tree'):
            phase(host, 'failed')
        assert (root / ENTRY).read_bytes() == b'edit after preview'


def prevent_relocation(fx):
    # 宿主已退出后只剩持久化更新凭据，不能以进程活跃作为阻止搬迁的依据。
    dest = fx.home / '目标卷'
    dest.mkdir(mode=0o700)
    storage(fx, ['ui-storage', 'set', 'data', dest])
    blocked = storage(fx, ['storage-bootstrap'])
    assert blocked['error'] and blocked['active']['data'] == str(fx.root)
    assert not list(dest.iterdir())


def restart_update(fx):
    tree = seed(fx, gate=True)
    root = body(fx, TREE[ENTRY])
    with fx.host() as host:
        key = selection(host, root)
        attempt, _, transfer_size = preview(host, key, ('tree', '1.0'))
        host.value(APPLY, **attempt)
        until((fx.http / 'body.reached').exists)
        # 测试源把响应停在中途；套接字必须暴露真实字节，而不是等到整个资产完成。
        small_files = transfer_size - len(tree['媒体/volume.dat'])
        row = until(lambda: status(host), lambda r: r.get('progress', {}).get('stage') == 'downloading'
                    and small_files < r['progress']['completed'] < transfer_size)
        assert row['progress']['total'] == transfer_size and row['token'] == attempt['token'], row
        host.crash()
    prevent_relocation(fx)
    (fx.http / 'body.release').touch()
    # 恢复只读已确认的计划；即使原发布目标消失也不能换版本或重新选择发行项。
    (fx.root / 'resource/Game' / FOLDER / release_path('cn', 'tree')).unlink()
    with fx.host() as host:
        row = phase(host, 'interrupted')
        assert row['token'] == attempt['token']
        # 发起恢复的仍是原任务；凭据不能被换成一次全新安装。
        assert (root / ENTRY).read_bytes() == TREE[ENTRY]
        host.value(APPLY, **attempt)
        assert_updated(host, (key, root), tree)


def integrity(fx):
    seed(fx, wizard=lambda media: damaged(media, 'digest'))
    # 传输的长度正确、内容摘要错误；检查网络完成本身不能触发发布。
    original = b'user build, still usable'
    root = body(fx, original)
    with fx.host() as host:
        key = selection(host, root)
        attempt, _, _ = preview(host, key, ('digest', '1.0'))
        host.value(APPLY, **attempt)
        error = phase(host, 'failed', 'interrupted')
        assert error['error'] and (root / ENTRY).read_bytes() == original
        assert (root / 'save.dat').read_bytes() == b'not in target'


def corrected_entry(fx):
    seed(fx)
    root = body(fx, b'my renamed executable')
    moved = (root / ENTRY).rename(root / 'custom.exe')
    with fx.host() as host:
        original = bind(host, root, moved.name)
        key = {'gameId': GAME, 'jobId': original['jobId']}
        attempt, changes, _ = preview(host, key, ('tree', '1.0'))
        # 更新的是发布正文，而非用官方入口替换先前手动选定的主程序。
        assert changes[ENTRY] == 'add' and moved.name not in changes
        host.value(APPLY, **attempt)
        assert_updated(host, (key, root), TREE)
        assert host.value('gameStatus', gameId=GAME)['imported']['entry'] == moved.name
        assert moved.read_bytes() == b'my renamed executable'
