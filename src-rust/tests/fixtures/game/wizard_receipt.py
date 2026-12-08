"""在专用 X 显示器上丢失真实监督进程的退出回执；不需要 Wine 或外部介质。"""

from contextlib import ExitStack
from dataclasses import dataclass
from pathlib import Path
from socketserver import BaseRequestHandler, UnixStreamServer
from tempfile import TemporaryDirectory
import json
import os
import select
import signal
import sys

from game.cases import enqueue
from game.seed import ENTRY, FOLDER, GAME, TREE, seed
from game.volume_recovery import wizard, wizard_image
from game.wizard import authorize
from support.host import Fixture, serving, until


# 复用本地 UMU 夹具的执行边界；本程序不安装游戏，也不写任何产品回执。
RUNNER = '''#!/usr/bin/python3
from pathlib import Path
import os, socket, sys
image, = map(Path, sys.argv[1:])
# 只校验 UMU 获得的工作目录和载荷，不执行下载安装介质本身。
assert image.parent == Path.cwd() and image.read_bytes()[:2] == b'MZ'
prefix = Path(os.environ['WINEPREFIX'])
assert (prefix / 'dosdevices/g:').resolve() == prefix.parent
assert os.environ['PROTON_VERB'] == 'waitforexitandrun'
home = Path(os.environ['HOME'])
# 先关闭日志再握手，确保父端看见的是完整的 runner/监督者 PID 对。
log = (home / 'wizard-launches').open('a')
with log:
    print(os.getpid(), os.getppid(), file=log)
with socket.socket(socket.AF_UNIX) as control:
    control.settimeout(20)
    status = control.connect_ex(str(home / 'wizard-ready'))
    assert status == 0, os.strerror(status)
    # 没收到父端放行，退出本身不能作为回执故障场景的有效证据。
    assert control.recv(1) == b'x'
'''


def local_runtime(home):
    # 只发现本轮的执行入口，不读取 Steam 外盘、系统 Proton 或玩家的运行时目录。
    os.environ.update(UMU_FOLDERS_PATH=str(home), XDG_DATA_DIRS=str(home / 'system-data'))
    for key in ('STEAM_COMPAT_CLIENT_INSTALL_PATH', 'STEAM_COMPAT_LIBRARY_PATHS',
                'SSMT4_RAW_INSTALLER_LOG', 'WAYLAND_DISPLAY', 'WAYLAND_SOCKET'):
        os.environ.pop(key, None)
    proton = home / 'umu/compatibilitytools/Fixture/proton'
    # 测试入口保留真实的 UMU 转发层，避免绕过产品对 Proton 路径的选择。
    launcher = home / 'bin/umu-run'
    for tool, program in ((proton, RUNNER), (launcher, '#!/bin/sh\nexec "$PROTONPATH/proton" "$@"\n')):
        tool.parent.mkdir(parents=True)
        tool.write_text(program)
        tool.chmod(0o700)


def process_handle(stack, pid):
    # PID 只用于打开句柄。等待和发送信号均通过句柄绑定同一进程。
    fd = os.pidfd_open(pid)
    stack.callback(os.close, fd)
    return fd


def preserve_scene(fx, job):
    dest = fx.root / 'Game' / job
    # 即便现场有与发行摘要匹配的入口，也不能用它替代未收到的退出回执。
    files = {dest / FOLDER / ENTRY: TREE[ENTRY], dest / FOLDER / 'saves/kept.sav': b'player save',
             dest / 'Prefix/drive_c/users/player/kept.cfg': b'player prefix'}
    for path, body in files.items():
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
    setup = fx.folder(job) / '游戏资源/setup.exe'
    assert setup.read_bytes() == wizard_image()
    return snapshot((*files, setup))


def snapshot(paths):
    # 字节相同不代表原件仍在；同时保存设备号和 inode 来发现换件。
    saved = {}
    for path in paths:
        identity = path.lstat()
        saved[path] = (identity.st_dev, identity.st_ino, path.read_bytes())
    return saved


@dataclass(frozen=True)
class InstallerAttempt:
    fx: Fixture
    job: str
    record: dict
    launches: str
    attempt_file: Path
    started: Path
    receipt: Path

    def refuse_confirmation(self, host):
        assert 'value' not in host.reply('confirmInstaller', jobId=self.job, runtimeKey=self.record['runtime'])

    def assert_failed(self, host):
        job, fx, attempt = self.job, self.fx, self.record
        row = host.phase(job, 'failed')
        dest = fx.root / 'Game' / job
        error = row['error']
        assert '安装器中断，未登记' in error and all(str(p) in error for p in (dest / FOLDER, dest / 'Prefix')), row
        # 终态还要写入公共历史，但没有退出收据就不能发布安装登记。
        record = until(lambda: fx.game(job), lambda r: r['settled'])
        assert (record['phase'], record['attempt'], record['plan_sha256']) == ('failed', attempt['token'], attempt['sha']), record
        assert fx.query('SELECT phase,error FROM install_history WHERE job_id=?', (job,)) == ('failed', error)
        assert fx.query('SELECT count(*) FROM game_installations WHERE game_id=?', (GAME,)) == (0,)
        status = host.value('gameStatus', gameId=GAME)
        assert status['installed'] is None and status['job'] is None, status
        self.refuse_confirmation(host)

    def assert_preserved(self, log):
        assert log.read_text() == self.launches, '旧向导不应再次执行，新任务也须等待确认'
        # 保留此次启动记号与授权记录，且确保退出回执没有被重启流程补写。
        assert not self.receipt.exists() and self.started.read_text() == self.record['token']
        assert json.loads(self.attempt_file.read_bytes()) == self.record


def observe_attempt(fx, host, job):
    runtime = authorize(host, job)
    task = fx.folder(job)
    attempt_file, started, receipt = (task / f'installer-{name}' for name in ('attempt.json', 'started', 'exit.json'))
    log = fx.home / 'wizard-launches'
    launches = until(lambda: log.read_text() if log.exists() else '')
    attempt = json.loads(attempt_file.read_bytes())
    record = fx.game(job)
    assert record['phase'] == 'running_installer' and not record['settled'], record
    # 保留本轮实际授权的运行时、计划与启动记号，而非从重启后的状态倒推。
    assert (attempt['token'], attempt['sha'], attempt['runtime']) == (record['attempt'], record['plan_sha256'], runtime), attempt
    assert started.read_text() == attempt['token'] and not receipt.exists()
    return InstallerAttempt(fx, job, attempt, launches, attempt_file, started, receipt)


def running_processes(stack, attempt):
    child, supervisor = map(int, attempt.launches.split())
    args = (Path('/proc') / str(supervisor) / 'cmdline').read_bytes().split(b'\0')
    # 确认日志中的父进程确实属于这个任务和本轮启动，才允许强杀。
    expected = [b'--ssmt4-game-installer-supervisor', attempt.job.encode(), attempt.record['token'].encode(), b'']
    assert args[1:] == expected, args
    return process_handle(stack, child), process_handle(stack, supervisor)


def interrupt(ready, host, attempt):
    with ExitStack() as stack:
        # 只接受一次连接并直接控制执行者，不启动监听线程或请求处理器。
        channel = stack.enter_context(ready.get_request()[0])
        runner, owner = running_processes(stack, attempt)
        host.crash()
        signal.pidfd_send_signal(owner, signal.SIGKILL)
        assert select.select([owner], [], [], 5)[0], '监督进程未退出'
        with attempt.fx.host() as reopened:
            # 两个宿主都没见到退出回执；仍活着的本地执行者持有实际启动租约。
            reopened.phase(attempt.job, 'running_installer')
            attempt.refuse_confirmation(reopened)
            reopened.crash()
        assert not select.select([runner], [], [], 0)[0], '向导先于回执故障退出'
        channel.sendall(b'x')
        assert select.select([runner], [], [], 5)[0], '受控执行者未退出'


def run(fx):
    local_runtime(fx.home)
    seed(fx, wizard=wizard)
    log = fx.home / 'wizard-launches'
    requests = fx.http / 'requests.jsonl'
    address = str(fx.home / 'wizard-ready')
    with UnixStreamServer(address, BaseRequestHandler, bind_and_activate=False) as ready, fx.host() as host:
        # 执行者必须等待这条私有连接，才能在监督进程被杀后单独退出。
        ready.server_bind()
        ready.server_activate()
        ready.socket.settimeout(10)
        job = enqueue(host, 'wizard')
        host.phase(job, 'awaiting_installer')
        original_requests = requests.read_bytes()
        attempt = observe_attempt(fx, host, job)
        originals = preserve_scene(fx, job)
        interrupt(ready, host, attempt)
    assert not attempt.receipt.exists(), '监督进程不应在强杀后留下退出回执'
    with fx.host() as host:
        attempt.assert_failed(host)
    with fx.host() as host:
        # 跨第二次启动再次读取已结算失败，再由用户显式创立新任务。
        attempt.assert_failed(host)
        # 对照首次授权前的基线，确认两个重启都未重新获取既有介质。
        assert requests.read_bytes() == original_requests, '旧任务不应重下介质'
        retry = enqueue(host, 'wizard')
        assert retry != job
        host.phase(retry, 'awaiting_installer')
        # 新任务可以获取安装器，但未授权之前仍不能启动执行者。
        assert not (fx.folder(retry) / 'installer-started').exists()
    attempt.assert_preserved(log)
    # 比较强杀前的快照，不能只检查第二次入队后目录还存在。
    assert snapshot(originals) == originals, '保留介质、游戏文件、存档和原 Prefix 的身份与字节'


if __name__ == '__main__':
    display = os.environ.get('DISPLAY')
    if not display or display != os.environ.get('SSMT4_WIZARD_TEST_DISPLAY'):
        raise RuntimeError('未选择专用测试显示器')
    (binary,) = sys.argv[1:]
    with TemporaryDirectory(prefix='wizard-receipt-') as tmp:
        base = Path(tmp)
        fx = Fixture(Path(binary).resolve(), base / 'home', base / 'http')
        fx.http.mkdir(mode=0o700)
        with serving(fx.http):
            run(fx)
