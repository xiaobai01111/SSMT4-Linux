"""在独立 X 显示器和临时 HOME 验收真实 NSIS、Proton 与 umu-run；不替换任何执行器。

将同目录的 wizard.nsi 分别以 -DOUTPUT=…/single.exe 和
-DADJACENT -DOUTPUT=…/adjacent.exe 编译，把两个产物所在目录作为 tools 参数。
"""

from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
import os
import subprocess
import sys

from support.host import Fixture, serving
from game.cases import enqueue
from game.maintenance import manage
from game.seed import ENTRY, FOLDER, GAME, TREE, release, seed


def setup_releases(media, tools):
    # 只有固定产物摘要可以签收向导；安装介质自身的 PE 摘要不能代替它。
    digest = sha256(TREE[ENTRY]).hexdigest()
    setup = 'media/setup.exe'
    action = dict(kind='installer', setup=setup, entrySha256=digest)
    single = media.asset((setup, (tools / 'single.exe').read_bytes()))
    # 归档内向导只复制它旁边的介质。路径、工作目录或分卷读取错误都会在目标验收失败。
    tree = {setup: (tools / 'adjacent.exe').read_bytes(), 'media/payload.bin': TREE[ENTRY]}
    archived = media.archive(tree, action)
    return [release('wizard', [single], action), release('archive-wizard', *archived)]


def seed_wizards(fx, tools, gate=False):
    return seed(fx, gate=gate, wizard=lambda media: setup_releases(media, tools))


def window():
    # 命令只查询本次测试专用 X 显示器，不激活玩家会话或其他程序的窗口。
    found = subprocess.check_output(['xdotool', 'search', '--sync', '--onlyvisible', '--name', '^SSMT4 Fixture Setup: Installation Folder$'], timeout=120)
    (wid,) = found.decode().splitlines()
    return wid


def choose(wid, action):
    # 目录页的 Alt+D 选中目标编辑框，只改默认 C:\ 的驱动器字母，保留 Unicode 文件夹名。
    subprocess.run(['xdotool', 'windowfocus', '--sync', wid], check=True, timeout=5)
    if action == 'cancel':
        keys = ['Escape', 'Return']
    elif action == 'wrong-drive':
        keys = ['Return']
    else:
        keys = ['alt+d', 'Home', 'Delete', 'g', 'Return']
    subprocess.run(['xdotool', 'key', '--clearmodifiers', '--delay', '160', *keys], check=True, timeout=10)


def confirm(host, job):
    host.phase(job, 'awaiting_installer')
    # 前台尚未许可时，新 Prefix 不应已经出现一个向导窗口。
    seen = subprocess.run(['xdotool', 'search', '--onlyvisible', '--name', '^SSMT4 Fixture Setup:'], stdout=subprocess.PIPE)
    assert seen.returncode == 1, seen.stdout
    authorize(host, job)
    return window()


def authorize(host, job):
    details = host.value('installerDetails', jobId=job)
    assert details['windowsDir'] == 'G:\\' + FOLDER, details
    # 显示给用户的运行时来自本机扫描；不要把 PROTONPATH 或安装器路径作为 RPC 参数提交。
    (runtime,) = details['runtimes']
    row = host.value('confirmInstaller', jobId=job, runtimeKey=runtime['key'])
    assert (row['jobId'], row['phase']) == (job, 'running_installer'), row
    return runtime['key']


def verify_installation(fx, host, job):
    # 归档和 EXE 安装介质不是游戏正文。校验向导实际生成的入口，日志则独立保留。
    report = manage(host, job, 'verifyGame')
    assert report['phase'] == 'complete' and report['verifiedFiles'] == 1, report
    logs = host.value('gameStatus', gameId=GAME)['containerLogs']
    directory = fx.root / 'logs/Game' / job
    raw = os.environ.get('SSMT4_RAW_INSTALLER_LOG') == '1'
    assert logs == {'directory': str(directory), 'available': raw}, logs
    if not raw:
        assert not directory.exists(), '默认不保留向导 stdout 或 stderr'
        return
    output = directory / 'container.log'
    assert 0 < output.stat().st_size <= 4 * 1024 * 1024 and output.stat().st_mode & 0o077 == 0


def final_state(fx, host, outcome):
    job, action = outcome
    good = action not in ('cancel', 'wrong-drive')
    host.phase(job, 'complete' if good else 'failed')
    assert fx.query('SELECT count(*) FROM game_installations WHERE game_id=?', (GAME,)) == (int(good),)
    dest = fx.root / 'Game' / job
    assert (dest / 'Prefix/drive_c').is_dir()
    assert os.readlink(dest / 'Prefix/dosdevices/g:') == '../..'
    # 误选 C: 也可能返回零；必须以受管目录中的验收字节判定成败。
    if good:
        assert (dest / FOLDER / ENTRY).read_bytes() == TREE[ENTRY]
        verify_installation(fx, host, job)
    else:
        assert not (dest / FOLDER / ENTRY).exists()


def unavailable(fx, host, job):
    host.phase(job, 'awaiting_installer')
    details = host.value('installerDetails', jobId=job)
    assert not details['runtimes'] and details['unavailable'], details
    # 伪造一个语法正确的摘要，不代表本地有可执行的 Proton；任务仍可保留。
    assert 'value' not in host.reply('confirmInstaller', jobId=job, runtimeKey='0' * 64)
    host.phase(job, 'awaiting_installer')
    assert not (fx.root / 'Game' / job / 'Prefix/drive_c').exists()
    host.value('cancel', jobId=job)
    host.phase(job, 'cancelled')
    assert fx.query('SELECT count(*) FROM game_installations') == (0,)


def run(fx, quality, action):
    with fx.host() as host:
        job = enqueue(host, quality)
        if action == 'no-runtime':
            return unavailable(fx, host, job)
        wid = confirm(host, job)
        # 运行中不可再次确认，宿主退出也不能杀掉或重启第三方向导。
        assert 'value' not in host.reply('cancel', jobId=job)
        if action == 'restart':
            host.crash()
        else:
            choose(wid, action)
            return final_state(fx, host, (job, action))
    with fx.host() as host:
        assert window() == wid
        choose(wid, action)
        final_state(fx, host, (job, action))


if __name__ == '__main__':
    binary, tools, quality, action = sys.argv[1:]
    # 主动拒绝默认桌面；测试调用者须先启动专属 Xvfb 并显式指定其显示号。
    if os.environ.get('DISPLAY') != os.environ['SSMT4_WIZARD_TEST_DISPLAY']:
        raise RuntimeError('未选择专用测试显示器')
    # 重启场景明确请求原始日志；普通成功场景验证即便向导有输出也不创建任务日志。
    os.environ.pop('SSMT4_RAW_INSTALLER_LOG', None)
    if action == 'restart':
        os.environ['SSMT4_RAW_INSTALLER_LOG'] = '1'
    with TemporaryDirectory(prefix='game-wizard-') as tmp:
        base = Path(tmp)
        fx = Fixture(Path(binary).resolve(), base / 'home', base / 'http')
        fx.http.mkdir(mode=0o700, exist_ok=False)
        with serving(fx.http):
            seed_wizards(fx, Path(tools))
            run(fx, quality, action)
