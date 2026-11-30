"""真实安装宿主、回环下载及两代资源配置下的规则事务。"""

import json
import shutil
import subprocess
from hashlib import sha256
from pathlib import Path

from download_center_host import until
from download_center_seed import environment
from game_install_maintenance import install, manage
from game_install_relocation import storage
from game_install_seed import ENTRY, GAME, FOLDER, TREE, descriptor, encoded, seed


def change_rules(fx, rules):
    root = fx.root / 'resource/Game' / FOLDER
    config = root / 'sources.toml'
    base = config.read_text().split('[[risk_control.rules]]')[0]
    config.write_text(base + rules)
    package = root / 'manifests/package.json'
    content = json.loads(package.read_bytes())
    # 配置确切字节随交付单一起更新，模拟资源修订变化。
    content['files'] = [descriptor('sources.toml', config.read_bytes()) if row['path'] == 'sources.toml'
                        else row for row in content['files']]
    package.write_bytes(encoded(content))


def perform(host, job, operation, **params):
    # 维护请求的回执只表示接单，读到终态才允许检查文件。
    result = host.value(operation, gameId=GAME, jobId=job, **params)
    assert result['phase'] == 'running', result
    return until(lambda: host.value('gameStatus', gameId=GAME)['maintenance'],
                 lambda state: state and state['phase'] != 'running')


def declared(fx):
    data = TREE['媒体/setup.exe']
    port = (fx.http / 'ports').read_text().splitlines()[0]
    # 同一个已知有效的载荷同时用于新增包装器和替换发行资产，回执须分别记录原态。
    payload = f'url = "http://127.0.0.1:{port}/asset1"\nsize = {len(data)}\nsha256 = "{sha256(data).hexdigest()}"'
    return f'''[[risk_control.rules]]
action = "disable"
path = "媒体/setup.exe"
[[risk_control.rules]]
action = "install"
path = "./Hello.exe"
{payload}
[[risk_control.rules]]
action = "install"
path = "媒体/CursorHi@1.25x.png"
{payload}
[[risk_control.rules]]
action = "launcher"
path = "Hello.exe"
[[risk_control.rules]]
action = "set_field"
format = "json"
path = "player.json"
key_path = ["ABC"]
from = "123"
to = "456"
[[risk_control.rules]]
action = "set_field"
format = "toml"
path = "prefs.toml"
key_path = ["video", "fps"]
from = 30
to = 60
[[risk_control.rules]]
action = "replace_text"
path = "notes.txt"
from = "first"
to = "second"
'''


def cycle(host, job, plan):
    game, revision = plan
    run = lambda op, **params: perform(host, job, op, **params)
    # 冲突发生在整套落盘之前，其他动作不能越过失败条件。
    clash = game / '媒体/setup.exe.disable'
    clash.write_bytes(b'other')
    assert run('applyRules', revision=revision)['phase'] == 'failed'
    clash.unlink()
    # 同一预览连续应用两次，第二次必须验证已有结果。
    for _ in range(2):
        report = run('applyRules', revision=revision)
        assert report['phase'] == 'complete', report
    # 两份结构化配置验证类型、真实内容与未命中注释。
    assert json.loads((game / 'player.json').read_text())['ABC'] == '456'
    assert (game / 'prefs.toml').read_bytes() == b'[video]\nfps = 60 # keep\n'
    assert (game / 'notes.txt').read_bytes() == b'second\r\nunrelated\n'
    assert (game / 'Hello.exe').read_bytes() == TREE['媒体/setup.exe']
    assert (game / '媒体/CursorHi@1.25x.png').read_bytes() == TREE['媒体/setup.exe']
    assert clash.read_bytes() == TREE['媒体/setup.exe']
    assert manage(host, job, 'verifyGame')['phase'] == 'complete'


def migrate_profile(fx):
    legacy = fx.root / 'config/games' / f'{GAME}.conf'
    legacy.parent.mkdir(exist_ok=True)
    profile = {'info': {'name': '旧资料'}, 'launch': {'args': 'one=two'}}
    old_profile = {**profile, 'info': {**profile['info'], 'version': 'hand-entered'}}
    legacy.write_text(f'version=2\ngame_id={GAME}\ncustom=keep\nprofile_json={json.dumps(old_profile)}\n')
    # 独立原生入口迁移一次。移走整个旧文件后再次读取仍必须得到相同的资料。
    command = [fx.binary, 'ui-game-profile', 'read', GAME]
    def read_profile():
        return json.loads(subprocess.run(command, env=environment(fx.home), check=True, capture_output=True).stdout)
    assert read_profile() == profile
    assert json.loads(fx.query('SELECT profile FROM game_launch_profiles WHERE game_id=?', (GAME,))[0]) == profile
    assert 'custom=keep' in legacy.read_text() and 'profile_json=' not in legacy.read_text()
    backup = legacy.rename(legacy.with_suffix('.bak'))
    assert backup.is_file() and read_profile() == profile and not legacy.exists()


def launch_fixture(fx):
    root = fx.home
    # 工具和注册表辅助调用都隔离在夹具的 HOME。
    tool = root / 'Proton'
    tool.mkdir(exist_ok=True)
    (tool / 'toolmanifest.vdf').touch()
    proton = tool / 'proton'
    proton.touch(mode=0o700)
    binary = root / 'bin' / 'umu-run'
    binary.parent.mkdir(exist_ok=True)
    # 测试运行时记录真实 Rust / Electron 跨进程交付的 Windows 参数。
    binary.write_text('#!/usr/bin/python3\nimport json,sys,os\nwith open(os.environ["CAPTURE"],"a") as f: print(json.dumps(sys.argv[1:]),file=f)\n')
    binary.chmod(0o700)
    log = root / 'runner.jsonl'
    profile = {'runtime': {'proton': {'version': 'custom', 'directory': str(tool)}},
               'launch': {'args': '"two words"', 'env': [{'key': 'CAPTURE', 'value': str(log)}]}}
    env = environment(root) | {'SSMT4_RUNTIME_NODE': shutil.which('node')}
    command = [fx.binary, 'ui-game-profile']
    subprocess.run([*command, 'save', GAME], input=encoded(profile), env=env, check=True, capture_output=True)
    return lambda: subprocess.run([*command, 'launch', GAME], env=env, capture_output=True), log


def check_launch(launch, log, game):
    # 原生助手读取本地回执，包装器收到游戏子目录里的 Windows 路径。
    result = launch()
    assert result.returncode == 0, result.stderr
    call = json.loads(log.read_text().splitlines()[-1])
    assert call == [str(game / 'Hello.exe'), 'Z:' + str(game / ENTRY).replace('/', '\\'), 'two words'], call


def reject_changes(host, target, text):
    fx, job, game = target
    # 校验失败时，排在下载前的禁用动作也不能提前移动正文。
    wrong = text.replace(sha256(TREE['媒体/setup.exe']).hexdigest(), '0' * 64)
    for candidate in (wrong, text.replace('from = "123"', 'from = "different"')):
        change_rules(fx, candidate)
        view = host.value('previewRules', gameId=GAME, jobId=job)
        report = perform(host, job, 'applyRules', revision=view['revision'])
        assert report['phase'] == 'failed', report
        assert (game / '媒体/setup.exe').read_bytes() == TREE['媒体/setup.exe']
        assert not (game / 'Hello.exe').exists()


def rules(fx):
    seed(fx)
    with fx.host() as host:
        job = install(host, 'tree')
        migrate_profile(fx)
        data = dict(gameId=GAME, jobId=job)
        game = fx.root / 'Game' / job / FOLDER
        # 额外的玩家设置不在发行资产表中，还原后仍须逐字节一致。
        original = {'player.json': b'{ "ABC": "123" }\n', 'prefs.toml': b'[video]\nfps = 30 # keep\n',
                    'notes.txt': b'first\r\nunrelated\n'}
        for name, raw in original.items():
            (game / name).write_bytes(raw)
        text = declared(fx)
        # 必需中间层阻断整套，删掉它后的新修订拒绝旧确认。
        change_rules(fx, text + '[[risk_control.rules]]\naction="middleware"\n')
        old = host.value('previewRules', **data)
        result = perform(host, job, 'applyRules', revision=old['revision'])
        assert old['blocked'] and result['phase'] == 'failed'
        assert result['errorCode'] == 'GAME_RULES_MOD_UNSUPPORTED', result
        reject_changes(host, (fx, job, game), text)
        change_rules(fx, text)
        launch, log = launch_fixture(fx)
        # 必需前置在确认前不会下载或被悄悄跳过。
        assert launch().returncode != 0
        assert not log.exists()
        assert perform(host, job, 'applyRules', revision=old['revision'])['phase'] == 'failed'
        view = host.value('previewRules', **data)
        assert view['bytes'] == str(2 * len(TREE['媒体/setup.exe']))
        assert view['launcher'] == 'Hello.exe'
        cycle(host, job, (game, view['revision']))
        check_launch(launch, log, game)
    # 关闭宿主并移走线上配置，验证还原只依赖本安装的持久回执。
    offline = (fx.root / 'resource/Game' / FOLDER).rename(fx.home / 'offline')
    assert offline.is_dir()
    # 搬迁包括活动回执和备份，离线校验、包装与还原都须改用新卷。
    dest = fx.home / '迁移后'
    dest.mkdir(mode=0o700)
    storage(fx, ['ui-storage', 'set', 'data', dest])
    moved = storage(fx, ['storage-bootstrap'])
    assert moved['active']['data'] == str(dest) and not moved['error'], moved
    offline_restore(fx, job, original)


def offline_restore(fx, job, original):
    data = dict(gameId=GAME, jobId=job)
    with fx.host() as host:
        game = Path(host.value('gameStatus', gameId=GAME)['installed']['gameDir'])
        assert game == fx.home / '迁移后/Game' / job / FOLDER
        assert host.value('previewRules', **data)['phase'] == 'applied'
        assert manage(host, job, 'verifyGame')['phase'] == 'complete'
        launch, log = launch_fixture(fx)
        check_launch(launch, log, game)
        changed = game / 'notes.txt'
        saved = changed.read_bytes()
        # 回执只能撤销自己写入的字节，外部编辑必须报告冲突。
        changed.write_bytes(b'player change')
        assert perform(host, job, 'restoreRules')['phase'] == 'failed'
        assert changed.read_bytes() == b'player change'
        changed.write_bytes(saved)
        assert perform(host, job, 'restoreRules')['phase'] == 'complete'
        launch, _ = launch_fixture(fx)
        # 资源离线且执行过还原时，仍可识别本代已经知道的前置要求。
        assert launch().returncode != 0
        assert not (game / 'Hello.exe').exists()
        assert not (game / '媒体/setup.exe.disable').exists()
        # 离线还原既覆盖受管文件，也覆盖整套规则修改的附加配置。
        for name, raw in (original | TREE).items():
            assert (game / name).read_bytes() == raw, name
