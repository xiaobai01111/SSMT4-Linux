"""用正式宿主验收当前清单钉选的 ReShade 安装器；只读取和提取数据，不启动 EXE。"""

from contextlib import contextmanager
from dataclasses import dataclass
from functools import partial
from hashlib import file_digest
from pathlib import Path
from tempfile import TemporaryDirectory
import ctypes as c
import errno
import json
import shutil
import socket
import subprocess
import sys
import time
import tomllib

from download.seed import environment, seed_resource_index
from support.host import Fixture, host_lifetime
from support.trace import syscall_number


REPO = Path(__file__).resolve().parents[4]
GAME_FOLDER = REPO / 'resource/Game/Wuthering Waves'
SOURCE = 'reshade-addon'
DLL = 'ReShade64.dll'


@dataclass(frozen=True)
class Release:
    pin: dict
    package: Path

    @property
    def receipt(self):
        return self.package / 'receipt.json'

    @property
    def library(self):
        return self.package / 'files' / DLL

    def selection(self):
        return dict(source=SOURCE, version=self.pin['version'])

    def enqueue(self, host):
        return host.value('enqueueMigoto', **self.selection())


# 对应 libseccomp 的 scmp_arg_cmp 布局，避免通过可变参数传递结构体。
class SocketFilter(c.Structure):
    _fields_ = [('arg', c.c_uint), ('op', c.c_uint), ('a', c.c_uint64), ('b', c.c_uint64)]


def without_internet():
    # 限制子进程只能创建 Unix socket，确保直连和代理都无法联网，宿主 IPC 仍可用。
    api = c.CDLL('libseccomp.so.2')
    api.seccomp_init.argtypes = [c.c_uint32]
    api.seccomp_init.restype = c.c_void_p
    api.seccomp_rule_add_array.argtypes = [c.c_void_p, c.c_uint32, c.c_int, c.c_uint, c.POINTER(SocketFilter)]
    api.seccomp_load.argtypes = [c.c_void_p]
    api.seccomp_release.argtypes = [c.c_void_p]
    allow, deny = 0x7fff0000, 0x00050000 | errno.ENETUNREACH
    context = api.seccomp_init(allow)
    assert context, '无法创建离线验收过滤器'
    try:
        # SCMP_CMP_NE：socket 的 domain 参数不是 AF_UNIX 时拒绝。
        rule = SocketFilter(0, 1, socket.AF_UNIX, 0)
        assert api.seccomp_rule_add_array(context, deny, syscall_number('socket'), 1, c.byref(rule)) == 0
        assert api.seccomp_load(context) == 0, '无法启用离线验收过滤器'
    finally:
        api.seccomp_release(context)


@contextmanager
def offline_host(fx):
    # 复用正常宿主的启动就绪与 stdin 退出协议，过滤器只作用在子进程。
    open_child = partial(subprocess.Popen, preexec_fn=without_internet)
    with fx.launch(open_child) as child:
        try:
            yield from host_lifetime(child)
        finally:
            child.kill()


def command(fx, args, payload=None):
    # 探测脚本取自主程序目录，预览和依赖检查不再要求安装 Node.js。
    runtime = args[0] == 'ui-game-profile'
    env = environment(fx.home)
    env.pop('SSMT4_RUNTIME_NODE', None)
    return subprocess.run([fx.binary, *args], input=json.dumps(payload), text=True, capture_output=True,
                          env=env, cwd=REPO if runtime else fx.home, timeout=20, preexec_fn=without_internet)


def cli(fx, args, payload=None):
    result = command(fx, args, payload)
    assert result.returncode == 0, (args, result.stderr)
    return json.loads(result.stdout)


def seed(fx):
    (fx.home / '.tmp').mkdir(mode=0o700)
    # 先让正式迁移登记空布局，不能让预置的活动清单冒充已获授权的业务根。
    subprocess.run([fx.binary, 'db', 'migrate'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=15, preexec_fn=without_internet)
    seed_resource_index(fx.home)
    manifest = fx.root / 'resource/3DMigoto/sources.toml'
    manifest.parent.mkdir(parents=True)
    shutil.copyfile(REPO / 'resource/3DMigoto/sources.toml', manifest)
    # 使用当前游戏交付单登记，不写入合成游戏收据，也不下载游戏正文。
    game = fx.root / 'resource/Game' / GAME_FOLDER.name
    shutil.copytree(GAME_FOLDER, game)
    cli(fx, ('storage-bootstrap',))
    return read_release(fx, manifest), tomllib.loads((game / 'sources.toml').read_text(encoding='utf-8'))


def read_release(fx, manifest):
    # 宿主与断言读取同一份活动清单，不硬编码版本、下载地址或摘要。
    sources = tomllib.loads(manifest.read_text(encoding='utf-8'))['sources']
    pin = next(item['pinned'] for item in sources if item['id'] == SOURCE)
    return Release(pin, fx.root / '3DMigoto/packages' / SOURCE / pin['version'])


def bind_body(fx, host, game):
    root = fx.home / 'game-body'
    entry = game['main_routine']['src']
    body = root / entry
    body.parent.mkdir(parents=True)
    # 路径预检只需一个可读、已登记的入口；不需要真正的 Windows 程序。
    body.write_bytes(b'Read-only inspection fixture, not a Windows executable')
    host.value('bindGameDirectory', gameId=game['id'], root=str(root), channel=game['default_channel'], entry=entry)


# 官方 HTTPS 传输不使用本地夹具的短超时；遇到终态或网络暂停立即报告诊断。
def wait_for_publication(host, job, receipt):
    deadline = time.monotonic() + 120
    while True:
        if receipt.is_file():
            return
        row = host.value('get', jobId=job)
        assert row['phase'] not in {'paused', 'failed', 'cancelled', 'complete'}, row
        assert time.monotonic() < deadline, ('等待官方 ReShade 发布超时', row)
        time.sleep(.1)


def sha256(path):
    with path.open(mode='rb') as contents:
        return file_digest(contents, 'sha256').hexdigest()


def check_publication(release, archive):
    # 两种摘要都从本次宿主实际下载或发布的字节计算，不能从冻结计划取得。
    assert {entry.name for entry in release.package.iterdir()} == {'receipt.json', 'files'}, release.package
    assert {entry.name for entry in release.library.parent.iterdir()} == {DLL}, release.package
    media = (archive.stat().st_size, sha256(archive))
    runtime = sha256(release.library)
    assert media == (release.pin['size'], release.pin['sha256']), media
    assert runtime == release.pin['direct']['runtime_sha256'], runtime
    # 日志给出本次实测凭据，便于把验收结果与当前清单逐项核对。
    print(f"ReShade {release.pin['version']}: 安装器 {media[0]} 字节 SHA-256 {media[1]}；DLL SHA-256 {runtime}", flush=True)
    check_receipt(release, media)


def check_receipt(release, media):
    receipt = json.loads(release.receipt.read_bytes())
    assert receipt['source'] == SOURCE and bytes(receipt['sha256']).hex() == media[1], receipt
    assert receipt['version'] == dict(version=release.pin['version'], size=media[0], publishedAt=release.pin['published_at']), receipt


@contextmanager
def keep_archive(fx):
    # 仅暂缓真实终态事务，避免在读取实际传输文件前，成功结算把它退役；不插入或伪造回执。
    # 触发器只拦截成功结算，下载和发布仍经过原样的正式流程。
    fx.script("CREATE TRIGGER hold_official_receipt BEFORE INSERT ON install_history "
              "WHEN NEW.kind='migoto' AND NEW.phase='complete' "
              "BEGIN SELECT RAISE(ABORT, '等待官方安装器证据'); END")
    try:
        yield
    finally:
        fx.script('DROP TRIGGER hold_official_receipt')


def install(fx, host, release):
    with keep_archive(fx):
        first = release.enqueue(host)
        job = first['jobId']
        assert first['phase'] == 'queued', first
        assert release.enqueue(host)['jobId'] == job
        archive = fx.folder(job) / 'migoto-assets/archive.zip'
        wait_for_publication(host, job, release.receipt)
        # 记录出现即表示原子改名已完成，实际下载文件尚未退役。
        check_publication(release, archive)
    host.phase(job, 'complete')
    # 确认离线重启只能消费已发布版本，而不是刚才的暂存安装器。
    assert not archive.exists(), archive
    return job


# 历史与当前列表都不能因重复提交出现第二个用户可见任务。
def check_job(host, job, release):
    row = release.enqueue(host)
    assert (row['jobId'], row['kind'], row['releaseId'], row['phase']) == (job, 'migoto', f"{SOURCE}:{release.pin['version']}", 'complete'), row
    assert row['total'] == row['received'] == release.pin['size'] and row['error'] is None, row
    assert [item['jobId'] for item in host.value('list', scope='history')['items']] == [job]
    assert not host.value('list', scope='active')['items']


def check_undeployed(fx, game):
    # 此专项只下载 ReShade，预检必须指出缺少独立的 WWMI 部署，不能把已下载等同于已部署。
    profile = dict(runtime=dict(mode='proton'), launch=dict(migotoMode='wwmi-dx12'))
    report = cli(fx, ('ui-game-profile', 'migoto-check', game), profile)
    checks = {item['id']: item for item in report['checks']}
    assert checks['backend']['status'] == checks['target']['status'] == 'verified', report
    assert checks['deployment']['status'] == 'missing' and '部署' in checks['deployment']['detail'], report
    assert not report['ready'] and 'reshade' not in checks, report


def check_runtime(fx, release, expected):
    # 未部署时单独调用正式预检使用的运行库校验函数，参数只提供实际发布路径及独立验证过的摘要。
    pin = release.pin
    digest = pin['direct']['runtime_sha256']
    payload = dict(op='migoto-files', kind='reshade', source=str(release.library), sha256=digest)
    runtime = cli(fx, ('game-runtime-query',), payload)
    local = command(fx, ('ui-migoto', 'local'), dict(source=SOURCE))
    status, detail = expected
    if status == 'verified':
        assert local.returncode == 0, local.stderr
        member = dict(path=str(release.library), target='dxgi.dll', size=release.library.stat().st_size, sha256=digest)
        assert runtime == dict(value=[member]), runtime
        assert json.loads(local.stdout) == [dict(version=detail, size=pin['size'], sha256=pin['sha256'],
                                                publishedAt=pin['published_at'])], local.stdout
        return
    # 两条路径都要独立拒绝篡改和缺件，不能只凭其中一个命令的非零退出判断通过。
    assert status == 'missing' and local.returncode == 1 and detail in local.stderr, local.stderr
    assert 'value' not in runtime and 'error' in runtime, runtime
    assert 'SHA-256' in runtime['error'], runtime


def damage_library(library):
    # 保留文件大小及 PE 头，只改变一个实际发布的字节，使摘要检查不可省略。
    with library.open(mode='r+b') as contents:
        contents.seek(-1, 2)
        tail = contents.read(1)
        contents.seek(-1, 2)
        changed = contents.write(bytes([tail[0] ^ 1]))
    assert changed == 1, library


def reject_broken_cache(host, release, runtime):
    for change, message in ((damage_library, 'SHA-256'), (Path.unlink, '缺少 ReShade64.dll')):
        change(release.library)
        answer = host.reply('enqueueMigoto', **release.selection())
        error = answer.get('error', '')
        assert 'value' not in answer and message in error, answer
        runtime(('missing', message))
    assert not host.value('list', scope='active')['items']


def exercise(fx):
    # 在线宿主与离线宿主共用同一份活动数据，只有联网权限不同。
    release, game = seed(fx)
    with fx.host() as host:
        job = install(fx, host, release)
        check_job(host, job, release)
        bind_body(fx, host, game)
    # 重启前的实际收据不能被离线的重复请求、预检或拒绝路径替换。
    original = (release.receipt.stat().st_ino, release.receipt.read_bytes())
    runtime = partial(check_runtime, fx, release)
    with offline_host(fx) as host:
        check_job(host, job, release)
        check_undeployed(fx, game['id'])
        runtime(('verified', release.pin['version']))
        reject_broken_cache(host, release, runtime)
        assert [item['jobId'] for item in host.value('list', scope='history')['items']] == [job]
    assert (release.receipt.stat().st_ino, release.receipt.read_bytes()) == original


if __name__ == '__main__':
    with TemporaryDirectory() as directory:
        root = Path(directory).resolve()
        exercise(Fixture(Path(sys.argv[1]).resolve(), root, root / 'http'))
