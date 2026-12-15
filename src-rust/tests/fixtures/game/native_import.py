"""用隔离配置和宿主检查原生目录登记；仅预览，不借用测试者的用户会话。"""

from pathlib import Path

from game.directory_import import bind, external_body, helper, resolved
from game.import_access import launch_fixture, moved_aside, prefix_tree
from game.seed import GAME

NATIVE = {'runtime': {'mode': 'native'}}
PROTON = {'runtime': {'mode': 'proton'}}


def reject(host, root, entry):
    response = host.reply('bindGameDirectory', gameId=GAME, root=str(root), channel='cn', entry=str(entry))
    assert 'value' not in response, response
    return response


def native_files(fx, root):
    # 用同样的内容对照文件后缀和权限。登记或预览一旦执行，标记就会暴露。
    program = root / 'Linux 启动' / 'Game'
    program.parent.mkdir(mode=0o700)
    for path in (program, program.with_suffix('.x86_64'), fx.home / 'outside'):
        path.write_text('#!/bin/sh\n: > "$HOME/native-ran"\n')
        path.chmod(0o700)
    (root / 'outside-link').symlink_to(fx.home / 'outside')
    (root / 'dangling').symlink_to(root / 'lost')
    return program


def register(fx, program, run):
    root = program.parents[1]
    entry = str(program.relative_to(root))
    with fx.host() as host:
        # 旧配置无 mode，不能凭执行位推选原生。明确保存后才接受无后缀入口。
        assert reject(host, root, entry)['errorCode'] == 'GAME_IMPORT_RUNTIME_MISMATCH'
        assert run('ui-game-profile', 'save', GAME, payload=NATIVE) == NATIVE
        # 普通存档、目录、越界链接、失效链接、绝对路径和点段都不能成为登记入口。
        for invalid in ('存档', 'Linux 启动', 'outside-link', 'dangling', program, '../outside', 'Linux 启动/../存档'):
            reject(host, root, invalid)
        assert host.value('gameStatus', gameId=GAME)['imported'] is None
        original = bind(host, root, entry)
        assert original['state'] == 'ready'
        resolved(fx, program, NATIVE)
        # 更正入口保留任务代次和私有前缀，不替换用户工作区。
        other = bind(host, root, entry + '.x86_64')
        assert other['jobId'] == original['jobId'] and original['prefix'] == other['prefix']
        return other


def after_restart(fx, run, binding):
    root, job = Path(binding['root']), binding['jobId']
    executable = root / binding['entry']
    prefix = Path(binding['prefix'])
    expected = prefix_tree(prefix)
    with fx.host() as host:
        def status():
            return host.value('gameStatus', gameId=GAME)['imported']

        # 重新打开宿主后先核对读回内容，再通过移动整个原根模拟外盘离线。
        assert status() == binding
        with moved_aside(root):
            assert status()['state'] == 'offline'
        assert status() == binding
        # 模式变化不能重用前一次校验。草稿可预览正确模式，实际启动仍读取已保存值。
        saved = run('ui-game-profile', 'read', GAME)
        assert saved == NATIVE
        assert str(executable) in run('ui-game-profile', 'preview', GAME, payload=saved)['command']
        assert run('ui-game-profile', 'save', GAME, payload=PROTON) == PROTON
        assert status()['state'] == 'runtimeMismatch'
        assert helper(fx, ('ui-game-profile', 'launch', GAME), {}).returncode != 0
        resolved(fx, executable, NATIVE)
        run('ui-game-profile', 'save', GAME, payload=NATIVE)
        # 文件名和磁盘身份未变时仍须检查当前执行权限。
        executable.chmod(0o600)
        assert status()['state'] == 'accessDenied'
        assert helper(fx, ('ui-game-profile', 'preview', GAME), saved).returncode != 0
        executable.chmod(0o700)
        assert status() == binding
        host.value('forgetGameDirectory', gameId=GAME, jobId=job)
        assert status() is None
    # 原生会话不维护 Wine 前缀，解绑也不得删除其中的持久数据。
    assert prefix_tree(prefix) == expected


def native_import(fx):
    root = external_body(fx)
    program = native_files(fx, root)
    run = launch_fixture(fx)
    # 解除关联后核对原磁盘对象及字节，防止把复制出来的正文当成原件。
    before = prefix_tree(root)
    binding = register(fx, program, run)
    after_restart(fx, run, binding)
    assert not (fx.home / 'native-ran').exists()
    assert prefix_tree(root) == before
