"""用临时外盘和真实宿主验收目录关联；不启动 Wine、发行商或桌面用户的程序。"""

from pathlib import Path
import fcntl
import json
import subprocess

from download.seed import environment
from game.failures import denied
from game.relocation import storage
from game.seed import ENTRY, FOLDER, GAME, encoded, fixture_path, seed


def bind(host, root, entry=''):
    host.value('bindGameDirectory', gameId=GAME, root=str(root), channel='cn', entry=entry)
    return host.value('gameStatus', gameId=GAME)['imported']


def reject_entry(host, root):
    reply = host.reply('bindGameDirectory', gameId=GAME, root=str(root), channel='cn', entry='missing.exe')
    assert 'value' not in reply


def helper(fx, args, payload):
    # 从与桌面相同的工作目录调用真实助手；测试只规划启动并验证部署门控。
    env = environment(fx.home)
    return subprocess.run([fx.binary, *args], env=env,
                          cwd=Path(__file__).resolve().parents[4], input=json.dumps(payload),
                          text=True, capture_output=True, timeout=10)


def resolved(fx, executable, profile=None):
    reply = helper(fx, ('ui-game-profile', 'paths', GAME), profile or {})
    assert reply.returncode == 0, reply.stderr
    assert json.loads(reply.stdout) == {'executable': str(executable), 'cwd': str(executable.parent)}


def external_body(fx):
    seed(fx)
    # 文件夹故意不按资源包命名；入口也不是根的直属文件。
    root = fx.home / '原 Prefix' / 'drive_c' / '游戏库' / '资料盘 A'
    (root / ENTRY).parent.mkdir(parents=True)
    (root / ENTRY).write_bytes(b'not an executable')
    (root / '存档').write_bytes(b'user data')
    return root


def check_workspace(host, root):
    imported = bind(host, root)
    assert imported['state'] == 'ready'
    assert not imported['associated']
    assert imported['entry'] == ENTRY
    mapping, prefix = Path(imported['gameDir']), Path(imported['prefix'])
    # 工作区中只有正文是映射；Prefix 永远不能跟随原游戏盘。
    assert mapping.is_symlink()
    assert mapping.resolve() == root
    assert mapping.parent == prefix.parent
    assert prefix.is_dir()
    assert not prefix.is_symlink()
    assert not prefix.is_relative_to(root)
    assert bind(host, root) == imported
    return imported


def check_no_ownership(host, job, mapping):
    assert host.value('gameStatus', gameId=GAME)['installed'] is None
    for op in ('verifyGame', 'uninstallGame'):
        assert 'value' not in host.reply(op, gameId=GAME, jobId=job)
    # 模拟运行会话持有实际游戏锁，跨窗口解除必须失败。
    with (mapping.parent.parent / ('.use-' + GAME)).open(mode='r+') as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert 'value' not in host.reply('forgetGameDirectory', gameId=GAME, jobId=job)
    assert 'value' not in host.reply('enqueueGame', gameId=GAME, channel='cn', quality='tree')
    assert not host.value('list', scope='history')['items']


def standalone(fx):
    root = external_body(fx)
    old = root / 'Old Launcher.exe'
    old.write_bytes(b'still present')
    profile = {'launch': {'executable': str(old), 'args': '-windowed'}, 'info': {'name': '示例'}}
    assert profile_action(fx, 'save', profile) == profile
    with fx.host() as host:
        binding = check_workspace(host, root)
        check_custom_entry(fx, host, (binding, profile))
        job = binding['jobId']
        check_no_ownership(host, job, Path(binding['gameDir']))
    # 真正迁移活动数据根，再用新宿主观察映射，而不是临时改展示路径。
    dest = fx.home / '新数据根'
    dest.mkdir(mode=0o700)
    storage(fx, ['ui-storage', 'set', 'data', dest])
    assert storage(fx, ['storage-bootstrap'])['active']['data'] == str(dest)
    mapping, prefix = dest / 'Game' / job / FOLDER, dest / 'Game' / job / 'Prefix'
    assert mapping.is_symlink()
    assert mapping.resolve() == root
    with fx.host() as host:
        other = correct_entry(fx, host, binding)
        moved = unplug(fx, host, other)
        host.value('forgetGameDirectory', gameId=GAME, jobId=job)
        # 断盘也能撤销，但源文件和独立 Prefix 不能被撤销操作清走。
        assert not mapping.is_symlink()
        assert prefix.is_dir()
        assert (moved / '存档').read_bytes() == b'user data'
        assert (moved / other.name).read_bytes() == b'not an executable'
        assert host.value('gameStatus', gameId=GAME)['imported'] is None


def profile_action(fx, action, payload=None):
    result = helper(fx, ('ui-game-profile', action, GAME), payload or {})
    assert result.returncode == 0, result.stderr
    return json.loads(result.stdout)


def check_custom_entry(fx, host, expected_state):
    binding, old = expected_state
    root = Path(binding['root'])
    # 留空重绑保留旧设置。相同的登记路径经用户明确确认后应覆盖仍存在的旧程序。
    assert profile_action(fx, 'read') == old
    resolved(fx, Path(old['launch']['executable']), old)
    assert bind(host, root, ENTRY) == binding
    expected = {**old, 'launch': {**old['launch'], 'executable': str(root / ENTRY)}}
    assert profile_action(fx, 'read') == expected
    resolved(fx, root / ENTRY, expected)
    # 草稿、真实保存和重新读取使用同一个相对路径，不能从当前工作目录解析。
    draft = {'launch': {'executable': ENTRY, 'args': '-windowed'}}
    resolved(fx, root / ENTRY, draft)
    assert profile_action(fx, 'save', draft) == draft
    resolved(fx, root / ENTRY, profile_action(fx, 'read'))
    for invalid in ('../Old.exe', 'bin/../Old.exe', 'C:/Other.exe', 'bin//Game.exe'):
        assert helper(fx, ('ui-game-profile', 'save', GAME), {'launch': {'executable': invalid}}).returncode != 0
    (root / 'Link.exe').symlink_to(root / ENTRY)
    assert helper(fx, ('ui-game-profile', 'paths', GAME), {'launch': {'executable': 'Link.exe'}}).returncode != 0
    assert profile_action(fx, 'read') == draft


def correct_entry(fx, host, binding):
    # 路径解析验证使用宿主返回的原根，不能从可执行文件的父目录反推出根。
    root = Path(binding['root'])
    resolved(fx, root / ENTRY)
    # 填错新入口不应先解除可以启动的旧登记。
    reject_entry(host, root)
    assert profile_action(fx, 'read')['launch']['executable'] == ENTRY
    resolved(fx, root / ENTRY)
    # 入口改名只更正根内路径，不能丢弃已创建的 Prefix 或分配新号。
    other = (root / ENTRY).rename(root / '新 入口.exe')
    assert host.value('gameStatus', gameId=GAME)['imported']['state'] == 'missingEntry'
    assert bind(host, root, other.name)['jobId'] == binding['jobId']
    assert profile_action(fx, 'read')['launch'] == {'executable': str(other), 'args': '-windowed'}
    resolved(fx, other)
    return other


def unplug(fx, host, entry):
    # 本例已把新入口移到原根顶层，换盘后让手动配置指向仍可读取的真正原件。
    root = entry.parent
    moved = root.rename(root.with_name('原盘暂离'))
    assert host.value('gameStatus', gameId=GAME)['imported']['state'] == 'offline'
    # 同一路径出现陌生目录不能算恢复；配置草稿也不能绕过此检查。
    root.mkdir(mode=0o700)
    assert host.value('gameStatus', gameId=GAME)['imported']['state'] == 'changed'
    profile = {'launch': {'executable': str(moved / entry.name)}}
    assert helper(fx, ('ui-game-profile', 'paths', GAME), profile).returncode != 0
    root.rmdir()
    original = moved.rename(root)
    assert host.value('gameStatus', gameId=GAME)['imported']['state'] == 'ready'
    return original.rename(moved)


def launcher_fixture(fx, receipt=None):
    # 和实际安装使用同样的收据布局，只创建专用临时库里的测试代次。
    if receipt is None:
        receipt = dict(jobId=41, gameId=GAME, folder=FOLDER, channel='cn', quality='tree', version='1',
                       entry='C:/Program Files/官方启动器/Launcher.exe', planSha256='1' * 64)
    task = fx.root / 'Game' / str(receipt['jobId'])
    prefix, game = task / 'Prefix', fixture_path(task, receipt['folder'])
    game.mkdir(parents=True)
    launcher = fixture_path(prefix / 'drive_c', receipt['entry'].removeprefix('C:/'))
    launcher.parent.mkdir(parents=True)
    launcher.write_bytes(b'installed portal')
    drives = prefix / 'dosdevices'
    drives.mkdir(mode=0o700)
    (drives / 'x:').symlink_to(fx.home)
    # 维护路径逐字节比对收据，使用发布器的紧凑 UTF-8 JSON，不能写带空格的展示格式。
    (task / '.ssmt4-game.json').write_bytes(encoded(receipt))
    keys = ('gameId', 'jobId', 'folder', 'channel', 'quality', 'version', 'entry', 'planSha256')
    with fx.writer() as db, db:
        inserted = db.execute("INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256) "
                              "VALUES(?,?,?,?,?,?,?,?)", tuple(receipt[k] for k in keys))
        # 此行必须和磁盘收据一起存在，后续宿主才会辨认这是关联启动器。
        assert inserted.rowcount == 1
    return launcher, game


def require_deploy_error(fx, expected):
    # CLI 部署自行开启写连接；关闭测试下载宿主后再执行。
    packages = {'importer': 'fixture', 'taskId': '41', 'mode': 'dx11', 'packages': {'library': 'v1', 'importer': 'v1'}}
    reply = helper(fx, ('ui-migoto', 'deploy'), packages)
    assert reply.returncode != 0 and expected in reply.stderr, reply.stderr


def check_associated_entry(fx, imported):
    sources = fx.root / 'resource' / '3DMigoto' / 'sources.toml'
    sources.parent.mkdir(exist_ok=False)
    sources.write_text(f"version='1.0.0'\n[[sources]]\nid='fixture'\nname='Fixture'\ngame_id='{GAME}'\nrepo='example/fixture'\n")
    # 测试新增的是活动清单，补全临时安装所需的版本账本。
    ledger = fx.root / 'resource/resource/package.toml'
    ledger.write_text(ledger.read_text() + '\n"3DMigoto" = "1.0.0"\n')
    assert imported['entry'] == ''
    require_deploy_error(fx, '.exe 入口')
    # 发行商启动器的已有配置不能被关联正文的相对入口改写。
    profile = {'launch': {'executable': '/custom/Launcher.exe'}}
    assert profile_action(fx, 'save', profile) == profile
    assert helper(fx, ('ui-game-profile', 'save', GAME), {'launch': {'executable': ENTRY}}).returncode != 0
    with fx.host() as host:
        root = imported['root']
        corrected = bind(host, root, ENTRY)
        assert corrected == {**imported, 'entry': ENTRY}
        assert profile_action(fx, 'read') == profile
        reject_entry(host, root)
        assert host.value('gameStatus', gameId=GAME)['imported'] == corrected
    # 登记补录后部署已越过正文门控，进入 Bridge 文件检查。
    require_deploy_error(fx, 'Bridge 可执行文件')


def preview_associated_migoto(fx):
    proton = fx.home / 'proton'
    proton.write_text('#!/bin/sh\nexit 1\n')
    proton.chmod(0o700)
    (fx.home / 'toolmanifest.vdf').touch()
    fx.script('UPDATE migoto_global SET enabled=1 WHERE id=1')
    profile = {'launch': {'migotoEnabled': True},
               'runtime': {'proton': {'version': 'custom', 'directory': str(fx.home), 'pressureVessel': False}}}
    reply = helper(fx, ('ui-game-profile', 'preview', GAME), profile)
    assert reply.returncode == 0, reply.stderr
    command = json.loads(reply.stdout)['command']
    # Node 只有收到已核验的正文和原启动器时才生成此任务的 Bridge 方案。
    assert '/3DMigoto/41/ssmt4-bridge.exe' in command, command


def with_launcher(fx):
    root = external_body(fx)
    launcher, game = launcher_fixture(fx)
    with fx.host() as host:
        initial = host.value('gameStatus', gameId=GAME)['installed']
        assert initial['online']
        assert initial['entryInPrefix']
        imported = bind(host, root)
        assert imported['jobId'] == '41'
        assert imported['associated']
        assert imported['state'] == 'ready'
        assert imported['windowsPath'].lower() == ('x:\\' + str(root.relative_to(fx.home)).replace('/', '\\')).lower()
    check_associated_entry(fx, imported)
    preview_associated_migoto(fx)
    with fx.host() as host:
        # 关联数据库不占用或改写收据要求的物理游戏目录。
        assert game.is_dir()
        assert not game.is_symlink()
        assert not any(game.iterdir())
        assert host.value('gameStatus', gameId=GAME)['installed'] == initial
        assert 'value' not in host.reply('uninstallGame', gameId=GAME, jobId='41')
        # 正文拒读时保留关联，但独立收据支持的普通官方启动器仍可解析。
        with denied(root / ENTRY):
            state = host.value('gameStatus', gameId=GAME)
            assert state['imported']['state'] == 'accessDenied' and state['installed'] == initial
            resolved(fx, launcher)
        # 即便设置里留有另一个前缀，C: 收据仍然属于原 Prefix；正文离线也不改启动器路径。
        moved = root.rename(root.with_name('用户带走的盘'))
        assert host.value('gameStatus', gameId=GAME)['imported']['state'] == 'offline'
        resolved(fx, launcher, {'launch': {'prefix': str(fx.home), 'executable': str(moved / ENTRY)}})
        host.value('forgetGameDirectory', gameId=GAME, jobId='41')
        after = host.value('gameStatus', gameId=GAME)
        assert after['installed'] == initial
        assert after['imported'] is None
        assert launcher.read_bytes() == b'installed portal'
        assert (moved / '存档').read_bytes() == b'user data'
        check_in_prefix(host, launcher.parents[2])


def check_in_prefix(host, drive):
    # 启动器也可能将正文装入自己的 C:。关联的对象只能是专用子目录。
    inside = drive / 'Games' / '另一份正文'
    inside.mkdir(parents=True)
    (inside / 'save.dat').write_bytes(b'local save')
    (drive.parent / 'dosdevices/c:').symlink_to('../drive_c')
    assert 'value' not in host.reply('bindGameDirectory', gameId=GAME, root=str(drive), channel='cn', entry='')
    assert bind(host, inside)['windowsPath'].lower() == 'c:\\games\\另一份正文'
    host.value('forgetGameDirectory', gameId=GAME, jobId='41')
    assert (inside / 'save.dat').read_bytes() == b'local save'
