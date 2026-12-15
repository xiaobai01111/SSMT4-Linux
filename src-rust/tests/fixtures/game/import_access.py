"""真实导入、访问门控与固定运行组件；所有文件都在临时 HOME 中。"""

from contextlib import closing, contextmanager
from pathlib import Path
import json
import os
import sqlite3
import subprocess
import sys

from download.archives import pe
from download.seed import environment
from game.directory_import import bind, external_body, helper, resolved
from game.directory_update import APPLY, CHECK, check
from game.failures import denied
from game.seed import ENTRY, GAME

COMPONENTS = {'proton': 'Proton', 'dxvk': 'DXVK'}
MISSING = {'proton': '所选 Proton 不可用，请安装或重新选择本机版本。',
           'dxvk': '请为游戏安装或重新选择所需的 DXVK 版本。'}
SCOPE_UNAVAILABLE = '无法建立游戏会话：需要可用的 systemd 用户服务和 cgroup v2。'


def component_trees(data):
    # 采用有有效负载的旧版收据，让真实组件管理器登记；另留可用版本以检验不会自动改选。
    for kind, label in COMPONENTS.items():
        for version in ('pinned', 'alternate'):
            write_component(data / label / 'Fixture' / version, kind, version)


def write_component(path, kind, version):
    path.mkdir(parents=True, exist_ok=False)
    (path / f'.ssmt4-{kind}.toml').write_text(
        f'id="fixture-{kind}-{version}"\nversion="{version}"\nfamily="Fixture"\n')
    if kind == 'proton':
        # 假入口只记录越过访问门的调用，绝不运行真正的 Wine 或游戏。
        executable = path / 'proton'
        executable.write_text('#!/bin/sh\n: > "$HOME/proton-ran"\nexit 97\n')
        executable.chmod(0o700)
        (path / 'toolmanifest.vdf').touch()
        dll = path / 'files/lib/wine/dxvk/x86_64-windows'
    else:
        dll = path / 'x64'
    # 真实组件检查还需要正确位置的 PE 文件，单有收据不会登记可用版本。
    dll.mkdir(parents=True)
    for name in ('dxgi.dll', 'd3d11.dll'):
        (dll / name).write_bytes(pe())


@contextmanager
def moved_aside(path, destination=None):
    away = path.rename(destination if destination is not None else path.with_name(f'.{path.name}.away'))
    try:
        assert not path.exists()
        yield away
    finally:
        # 恢复原 inode；即使失败路径留下了可覆盖的占位文件，也不保留占位。
        away.replace(path)


@contextmanager
def link_at(path, target):
    path.symlink_to(target)
    try:
        yield
    finally:
        path.unlink()


def launch_fixture(fx):
    runtime = fx.home / 'runtime'
    runtime.mkdir(mode=0o700)
    # 移除会话与显示变量，防止探针落入运行测试者的真实桌面会话。
    env = dict(environment(fx.home), XDG_RUNTIME_DIR=str(runtime))
    for name in ('DBUS_SESSION_BUS_ADDRESS', 'SYSTEMD_BUS_ADDRESS', 'DISPLAY', 'WAYLAND_DISPLAY'):
        env.pop(name, None)
    repo = Path(__file__).resolve().parents[4]

    def run(*args, payload=None, refusal=None):
        output = subprocess.run([fx.binary, *args], cwd=repo, env=env, input=json.dumps(payload) if payload else '',
                                text=True, capture_output=True, timeout=15)
        if refusal:
            # 启动拒绝必须来自真实助手状态码，不从标准输出解析成功回执。
            assert output.returncode == 1 and output.stderr.rstrip().endswith(refusal), output
            assert not (fx.home / 'proton-ran').exists()
            return None
        assert output.returncode == 0, output
        return json.loads(output.stdout)
    return run


def prefix_tree(prefix):
    # 不能只比文件字节：失败的启动也不应替换私有 Prefix、权限或链接。
    assert prefix.is_dir() and not prefix.is_symlink()
    def entry(path):
        metadata = path.lstat()
        content = os.readlink(path) if path.is_symlink() else path.read_bytes() if path.is_file() else None
        return metadata.st_dev, metadata.st_ino, metadata.st_mode, content

    return {path.relative_to(prefix): entry(path) for path in (prefix, *prefix.rglob('*'))}


def stored_profile(fx):
    return fx.query('SELECT CAST(profile AS BLOB) FROM game_launch_profiles WHERE game_id=?', (GAME,))[0]


def pinned_components(fx, run, paths):
    root, prefix = paths
    component_trees(fx.root)

    # 用真实本地列表确认来源和归属，不能从种子路径推断登记一定成功。
    def component(kind, version):
        versions = run(f'ui-{kind}', 'local')['versions']
        item, = [item for item in versions if item['id'] == f'fixture-{kind}-{version}']
        assert item['managed'] and item['packageType'] == 'binary', item
        assert Path(item['path']) == fx.root / COMPONENTS[kind] / 'Fixture' / version
        return item

    selected = {kind: component(kind, 'pinned') for kind in COMPONENTS}
    assert all(not row['missing'] and row['canRemove'] for row in selected.values())
    # 草稿使用变量而非预展开路径，预览才会验证本地组件解析。
    profile = {'info': {'displayName': 'Pinned test game'},
               'launch': {'args': '${DXVK_DIR}'},
               'runtime': {'mode': 'proton', 'proton': {'version': 'local:' + selected['proton']['id'], 'pressureVessel': False},
                           'dxvk': {'version': 'local:' + selected['dxvk']['id']}}}
    saved = run('ui-game-profile', 'save', GAME, payload=profile)
    before = stored_profile(fx), prefix_tree(prefix)
    assert json.loads(before[0]) == saved == profile
    # 同时保留另一个可用版本，区分明确拒绝与偷偷换成替代组件。
    for kind, row in selected.items():
        version = Path(row['path'])
        metadata = version.stat()
        with moved_aside(version):
            # 原路径失联后仍保留受管身份，但不能向界面提供卸载操作。
            assert component(kind, 'pinned') == {**row, 'missing': True, 'canRemove': False}
            assert not component(kind, 'alternate')['missing']
            run('ui-game-profile', 'launch', GAME, refusal=MISSING[kind])
            assert (stored_profile(fx), prefix_tree(prefix)) == before
        assert component(kind, 'pinned') == row
        assert (version.stat().st_dev, version.stat().st_ino) == (metadata.st_dev, metadata.st_ino)
    # 两个版本复位后仍要验证预览解析的是明确固定的 Proton、DXVK 和入口。
    restored = run('ui-game-profile', 'read', GAME)
    assert restored == profile
    command = run('ui-game-profile', 'preview', GAME, payload=restored)['command']
    for path in (Path(selected['proton']['path']) / 'proton', root / ENTRY, selected['dxvk']['path']):
        assert str(path) in command, command
    # 不借用真实用户会话；真实启动须已通过游戏、Prefix 和组件准备后才到此边界。
    run('ui-game-profile', 'launch', GAME, refusal=SCOPE_UNAVAILABLE)
    assert (stored_profile(fx), prefix_tree(prefix)) == before


def prepare_prefix(prefix):
    marker = prefix / 'user.reg'
    marker.write_bytes(b'private prefix')
    save = prefix / 'drive_c/users/player/save.dat'
    save.parent.mkdir(parents=True)
    save.write_bytes(b'user progress\0')
    # 用真实 Prefix 常见的自引用检测树检查是否会跟随链接重新扫描。
    (prefix / 'pfx').symlink_to('.')
    return marker


def assert_entry_resolution(fx, root, state):
    if state == 'ready':
        resolved(fx, root / ENTRY)
        return
    # 即使草稿指定的是另一个可用文件，也不能借它绕过登记。
    alternative = root / 'alternative.exe'
    result = helper(fx, ('ui-game-profile', 'paths', GAME), {'launch': {'executable': str(alternative)}})
    assert result.returncode != 0, result.stdout


def import_observer(fx, host, root):
    initial = bind(host, root)
    prefix = Path(initial['prefix'])
    marker = prepare_prefix(prefix)
    original_prefix = prefix_tree(prefix)
    prefix_id, marker_id = prefix.stat().st_ino, marker.stat().st_ino
    key = dict(gameId=GAME, jobId=initial['jobId'])

    def row():
        return fx.query('SELECT * FROM game_directory_imports WHERE game_id=?', (GAME,))

    original = row()
    assert original is not None
    # 先冻结真实更新计划，后续访问故障不能改变计划或已登记的业务行。
    plan = check(host, key)
    assert plan['phase'] == 'ready' and plan['replaced'] > 0

    def observe(state):
        report = host.value('gameStatus', gameId=GAME)
        assert report['imported'] == {**initial, 'state': state}, report
        assert report['installed'] is None and row() == original
        assert report['externalUpdate'] == plan, report['externalUpdate']
        assert prefix.stat().st_ino == prefix_id and marker.stat().st_ino == marker_id
        assert marker.read_bytes() == b'private prefix'
        assert_entry_resolution(fx, root, state)

    def refuse_changes(state, code):
        observe(state)
        # 检查、应用和重绑走不同入口，均须按同一个访问状态拒绝。
        attempts = [(CHECK, {**key, 'quality': 'tree'}), (APPLY, {**key, 'token': plan['token']}),
                    ('bindGameDirectory', dict(gameId=GAME, root=str(root), channel='cn', entry='alternative.exe'))]
        for op, fields in attempts:
            answer = host.reply(op, **fields)
            assert 'value' not in answer and answer.get('errorCode') == code, (op, answer)
        observe(state)

    return initial, original_prefix, observe, refuse_changes


def verify_entry_access(paths, observe, refuse_changes):
    root, prefix = paths
    entry = root / ENTRY
    # 入口暂歇和同名链接不是同一种故障；链接仍指向真实但不再登记的入口文件。
    with moved_aside(entry, entry.with_suffix('.saved')) as moved:
        observe('missingEntry')
        with link_at(entry, moved.name):
            refuse_changes('unknown', 'GAME_IMPORT_STATUS_UNKNOWN')
    # 权限门必须覆盖入口、外盘的父目录和托管工作区的绑定凭证。
    for node in [entry, entry.parent, root, root.parent, prefix.parent / '.ssmt4-import']:
        with denied(node):
            refuse_changes('accessDenied', 'GAME_IMPORT_ACCESS_DENIED')


def access_states(fx):
    root = external_body(fx)
    # 此用例先保存原生模式，登记入口本身也必须具有执行权限。原始内容和后备入口保持不变。
    (root / ENTRY).chmod(0o700)
    (root / 'alternative.exe').write_bytes(b'never run')
    fallback = fx.home / 'outside.exe'
    fallback.write_text('#!/bin/sh\n: > "$HOME/fallback-ran"\n')
    fallback.chmod(0o700)
    run = launch_fixture(fx)
    # 故意配置可执行的外部后备入口，以识别任何真正绕过登记的启动。
    profile = {'runtime': {'mode': 'native'}, 'launch': {'executable': str(fallback)}}
    assert run('ui-game-profile', 'save', GAME, payload=profile) == profile
    saved = stored_profile(fx)
    with fx.host() as host:
        initial, original_prefix, observe, refuse_changes = import_observer(fx, host, root)
        prefix = Path(initial['prefix'])
        observe('ready')
        with moved_aside(root):
            observe('offline')
            run('ui-game-profile', 'launch', GAME, refusal='导入的游戏源目录离线')
            assert not (fx.home / 'fallback-ran').exists()
            assert stored_profile(fx) == saved
            assert prefix_tree(prefix) == original_prefix
        observe('ready')
        verify_entry_access((root, prefix), observe, refuse_changes)
        observe('ready')
        assert (root / ENTRY).read_bytes() == b'not an executable'
        assert (root / '存档').read_bytes() == b'user data'
    # 重新打开宿主也须读取原登记，不能只在旧进程内缓存一次正确的视图。
    with fx.host() as reopened:
        assert reopened.value('gameStatus', gameId=GAME)['imported'] == initial
    recovery_preview(fx, root)
    pinned_components(fx, run, (root, prefix))


def verify_rebuild_entries(root, inspect):
    inspect()
    entry = root / ENTRY
    for node in [entry, root]:
        with denied(node):
            inspect('dataRecovery.reason.importAccessDenied')
    with moved_aside(entry, entry.with_suffix('.saved')) as moved:
        inspect('dataRecovery.reason.importMissingEntry')
        with link_at(entry, moved.name):
            inspect('dataRecovery.reason.importUnknown')
    # 权限恢复及换回原入口后，同一可信对象又可以进入候选列表。
    inspect()


def verify_rebuild_preview(fx, root, native):
    index = fx.root / 'Metadata/index.sqlite3'
    # 直接以只读连接观察可信头；重建预览不得向旧业务库或索引写入。
    with closing(sqlite3.connect(index.as_uri() + '?mode=ro', uri=True)) as db:
        def head():
            return db.execute('SELECT current FROM heads WHERE kind=? AND key=?', ('game_directory_imports', GAME)).fetchone()

        trusted = head()
        assert trusted and trusted[0]

        def inspect(reason=None):
            report = json.loads(native('ui-metadata', 'check'))
            row, = [r for r in report['rebuild']['items'] if r['kind'] == 'game_directory_imports' and r['key'] == GAME]
            assert row.get('reason') == reason and bool(row.get('id')) == (reason is None), row
            assert not fx.database.exists() and head() == trusted

        verify_rebuild_entries(root, inspect)


def recovery_preview(fx, root):
    def native(*args):
        return subprocess.run([fx.binary, *args], cwd=fx.home, env=environment(fx.home),
                              stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, check=True, timeout=10).stdout

    # 真实首启采集既有登记；随后仅移开已关闭、没有事务伴随文件的夹具业务库。
    native()
    source = fx.database
    assert not list(source.parent.glob(f'{source.name}-*'))
    with moved_aside(source, fx.home / 'original.sqlite3'):
        verify_rebuild_preview(fx, root, native)


if __name__ == '__main__':
    # 桌面探针在新建私有 HOME 使用同一组件负载，不运行任何安装脚本。
    home = Path(os.environ['HOME']).resolve()
    assert sys.argv[1:] == ['seed-components'] and home.name.startswith('ssmt4-import-window-')
    component_trees(home / '.SSMT4-Linux')
