"""只在 unshare 的私有挂载命名空间中运行；宿主没有挂载或绕过文件权限的能力。"""
from contextlib import ExitStack, closing, contextmanager
from dataclasses import InitVar, dataclass
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import time
import tomllib
import uuid


# 宿主与写探针都不能凭命名空间内的能力绕过只读挂载。
DROP = ['setpriv', '--bounding-set=-all', '--inh-caps=-all', '--ambient-caps=-all', '--no-new-privs', '--']
CONFIG = 'dataRecovery.reason.configReadOnly'
GAME = 'dataRecovery.reason.gameConfigReadOnly'
TARGET = 'dataRecovery.reason.targetReadOnly'
PREF = 'ui-preferences'
META = 'ui-metadata'
SETTLED = ('settled', None)
MIGOTO_ENABLED = 'SELECT enabled FROM migoto_global WHERE id=1'


# 命令由 Rust 夹具在 unshare 内调用，拒绝宿主挂载或 root 身份。
def private_mount_namespace(parent_ns):
    assert os.readlink('/proc/self/ns/mnt') != parent_ns and os.geteuid() != 0, '需要非 root 私有挂载命名空间'


@contextmanager
def directory_fd(path):
    # 目录描述符也持有锁；在异常路径上仍要等子进程回收后再关闭。
    with ExitStack() as lifetime:
        fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
        lifetime.callback(os.close, fd)
        yield fd


def unmount(path):
    return subprocess.run(['umount', path], check=True)


@contextmanager
def tmpfs(path, options, *, layers=1):
    # 只有临时卷挂载成功才卸载它；有的场景还要卸载下层的绑定。
    subprocess.run(['mount', '-t', 'tmpfs', '-o', options, 'tmpfs', path], check=True)
    try:
        yield
    finally:
        for _ in range(layers):
            unmount(path)


@contextmanager
def managed_child(argv, **options):
    with subprocess.Popen(argv, **options) as child:
        try:
            yield child
        finally:
            # 必须在 Popen 等待前发出终止信号，不能让故障用例卡在清理阶段。
            if child.poll() is None:
                child.kill()


def ro_query(path, sql):
    # 用短只读连接观察文件，不从夹具提前回放业务事务。
    with closing(sqlite3.connect(path.as_uri() + '?mode=ro', uri=True, timeout=2)) as db:
        return db.execute(sql).fetchall()


def disable_migoto(connection):
    # 这一行已登记为开启；真实事务提交后才可用它区分两种恢复进度。
    with closing(connection) as db, db:
        assert db.execute('UPDATE migoto_global SET enabled=0 WHERE id=1 AND enabled=1').rowcount == 1


def migoto_value(db):
    return ro_query(db, MIGOTO_ENABLED)[0][0]


def wait_for_database_commit(db, child):
    # 不靠日志猜测提交点：在另一连接中看到值才表示实际提交。
    end = time.monotonic() + 10
    while migoto_value(db) != 1:
        assert child.poll() is None and time.monotonic() < end, '数据库未到达已提交边界'
        time.sleep(.01)


def apply_after_database_commit(fixture, fault):
    # 共享目录锁允许预检读，但阻塞配置发布的独占锁。
    with ExitStack() as lifetime:
        lock = lifetime.enter_context(directory_fd(fixture.config))
        fcntl.flock(lock, fcntl.LOCK_SH)
        # 先阻断配置发布再启动助手，以免数据库提交后抢先发布。
        child = lifetime.enter_context(managed_child(
            [*fixture.host, META, 'apply'], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            cwd=fixture.home, env=fixture.env))
        wait_for_database_commit(fixture.config / 'ssmt4.sqlite3', child)
        fault()
        fcntl.flock(lock, fcntl.LOCK_UN)
        out, err = child.communicate(timeout=10)
        assert child.returncode == 1 and not out, (out, err)
        return err


def image(path):
    # 同时比较 inode 和内容，确保失败后没有发生字节相同的替换。
    return path.stat().st_ino, path.read_bytes()


def kernel_probe(path):
    caps = next(line.split()[1] for line in Path('/proc/self/status').read_text().splitlines() if line.startswith('CapEff:'))
    assert os.geteuid() != 0 and int(caps, 16) == 0
    # 探针不能复用已存在文件，否则 EEXIST 会掩盖挂载错误。
    try:
        path.touch(exist_ok=False)
    except OSError as e:
        assert e.errno == errno.EROFS, e
    else:
        raise AssertionError('mount writable')


def mount_id(path):
    return subprocess.check_output(['findmnt', '-nro', 'ID', '-T', path]).strip()


def remount(path, original_id, readonly):
    # 使用 remount,bind 保持原挂载身份，不新建可读的替代路径。
    subprocess.run(['mount', '-o', 'remount,bind,' + ('ro' if readonly else 'rw'), path], check=True)
    assert mount_id(path) == original_id and bool(os.statvfs(path).f_flag & os.ST_RDONLY) == readonly
    if readonly:
        # 内核 EROFS 而不是 chmod；探针与正式宿主具有相同的 UID 和零有效能力。
        subprocess.run([*DROP, sys.executable, '-IB', __file__, 'probe', path / 'write-probe'], check=True)


@dataclass
class Fixture:
    home: Path
    host: InitVar[str]
    nested: InitVar[bool]

    def __post_init__(self, host, nested):
        home = self.home
        # 临时 HOME 必须新建，不能沿用另一场景的业务库或恢复索引。
        home.mkdir(exist_ok=False)
        self.host = [*DROP, host]
        self.env = {'HOME': str(home), 'XDG_CONFIG_HOME': str(home / 'xdg'), 'PATH': os.environ['PATH'],
                    'LC_ALL': 'C', 'SSMT4_NATIVE_LOG_PIPE': '1', 'SSMT4_OPERATION_ID': str(uuid.uuid4())}
        app = home / '.SSMT4-Linux'
        self.index = app / 'Metadata/index.sqlite3'
        # nested 只挂载单独的游戏目录；另一布局挂载整个活动配置卷。
        self.config = (app / 'config') if nested else (home / 'config-volume/active')
        self.games = self.config / 'games'
        self.mount = self.games if nested else self.config.parent
        # 全局设置场景须先绑定活动卷的父目录，再显式选中配置路径。
        if nested:
            self.call('storage-bootstrap')
        self.mount.mkdir(parents=True, exist_ok=True)
        subprocess.run(['mount', '--bind', self.mount, self.mount], check=True)
        self.mount_id = mount_id(self.mount)
        if not nested:
            self.config.mkdir(exist_ok=False)
            self.call('storage-bootstrap')
            self.call('ui-storage', 'set', 'config', str(self.config))
        active = self.reply('storage-bootstrap')
        assert active['error'] is None and active['active']['config'] == str(self.config), active

    def remount(self, readonly):
        remount(self.mount, self.mount_id, readonly)

    def call(self, *args, data='', failed=False):
        # 功能断言只从测试 HOME 下启动的实际宿主获取。
        p = subprocess.run([*self.host, *args], input=data, text=True, capture_output=True, cwd=self.home, env=self.env, timeout=15)
        assert p.returncode == int(failed), (args, p.returncode, p.stdout, p.stderr)
        if failed:
            assert not p.stdout.strip(), (args, p.stdout)
        return p

    def reply(self, *args, data=''):
        return json.loads(self.call(*args, data=data).stdout)

    def check_object(self, digest):
        # 头指针相同不足以证明可信内容未被覆盖；还要独立计算对象摘要。
        assert hashlib.sha256((self.index.parent / 'objects' / digest).read_bytes()).hexdigest() == digest

    def heads(self):
        rows = ro_query(self.index, 'SELECT kind,key,generation,current,previous FROM heads ORDER BY kind,key')
        for _, _, _, now, old in rows:
            for digest in filter(None, (now, old)):
                self.check_object(digest)
        return rows

    def plan(self, *keys, action='restore'):
        # 选择来自本轮核对的可信项，不接受脱离 reportId 的过期条目。
        report = self.reply(META, 'check')
        rows = [r for r in report['items'] if r['source'] == 'trusted' and (r['kind'], r['key']) in keys]
        assert len(rows) == len(keys) and all(r['state'] == 'changed' for r in rows), rows
        items = [{'id': r['id'], 'action': action} for r in rows]
        return self.reply(META, 'plan', data=json.dumps({'reportId': report['reportId'], 'items': items}))

    def progress(self, cmd, expected):
        phase, reason = expected
        # 同一待办批次在 status 和 check 中都要呈现相同阻断。
        report = self.reply(META, cmd)
        progress = report['planProgress']
        assert progress['phase'] == phase and progress.get('blocker') == reason, progress
        assert report['pending'] == (phase != 'settled'), report
        return progress['items']


def readonly_saves(f):
    f.call()
    f.call(PREF, 'home-games', 'select', 'trusted')
    f.call(PREF, 'home-games', 'add', 'outside')
    f.call(PREF, 'github-token', 'save', data='fixture-old')
    entry = f.config / 'global.conf'
    token = f.config / 'github.token'
    old, trusted, prior = image(token), image(entry), f.heads()
    receipts = 'SELECT id FROM receipts ORDER BY id'
    # 保存失败连恢复回执也不能新增，单看设置仍可读并不充分。
    before = ro_query(f.index, receipts)
    f.remount(True)
    for args, data in [(['home-games', 'select', 'outside'], ''), (['github-token', 'save'], 'fixture-new'), (['github-token', 'clear'], '')]:
        failure = f.call(PREF, *args, data=data, failed=True)
        # 结构化业务错误与一般 stderr 诊断分开检查。
        frames = [json.loads(line) for line in failure.stderr.splitlines() if line.startswith('{')]
        assert [r['errorCode'] for r in frames if r.get('kind') == 'businessError'] == ['CONFIG_READ_ONLY'], failure.stderr
    assert f.reply(PREF, 'github-token') is True and image(token) == old and image(entry) == trusted
    assert f.heads() == prior and ro_query(f.index, receipts) == before
    f.remount(False)
    return entry, trusted, prior


def outside_selection(trusted):
    # 只修改当前选中项，原始字节仍保留给重启后的发布验证。
    fields = tomllib.loads(trusted.decode())
    assert fields['version'] == 3 and fields['home_game_selected'] == 'trusted'
    outside = trusted.replace(b'home_game_selected = "trusted"\n', b'home_game_selected = "outside"\n')
    assert tomllib.loads(outside.decode()) == {**fields, 'home_game_selected': 'outside'}
    return outside


def restored_game(key):
    # 根据旧版公开字段核对整个发布候选，旧版原件应在原卷按原字节保全。
    return f'version = 3\ngame_id = "{key}"\nquality = "trusted"\n'.encode()


def global_settings(f):
    entry, trusted, prior = readonly_saves(f)
    # 先从外部改变已受信的配置，再登记还原选择。
    outside = outside_selection(trusted[1])
    entry.write_bytes(outside)
    f.plan(('config-home-games', 'global'))
    f.remount(True)
    f.call(META, 'apply', failed=True)
    queued = ('queued', CONFIG)
    assert not any(r['verified'] for r in f.progress('status', queued))
    f.progress('check', queued)
    assert image(entry) == (trusted[0], outside) and f.heads() == prior and not list(f.config.glob('.ssmt4-recovery-*'))
    f.remount(False)
    # 重新可写后核对归档仍是只读期间未变动的那个原件。
    f.progress('apply', SETTLED)
    assert entry.read_bytes() == trusted[1] and [image(p / entry.name) for p in f.config.glob('.ssmt4-recovery-*')] == [(trusted[0], outside)]
    assert f.reply(PREF, 'home-games', 'select', 'outside')['selected'] == 'outside'


def early_mixed(f, keys, db):
    f.remount(True)
    # 游戏子挂载的故障不能阻止同一父卷上的全局设置独立保存。
    assert f.reply(PREF, 'github-token', 'save', data='independent-fixture') is True
    f.call(META, 'apply', failed=True)
    assert not any(r['verified'] for r in f.progress('check', ('queued', GAME))) and migoto_value(db) == 0
    cancel = f.reply(META, 'cancel')
    assert not cancel['pending'] and cancel['planProgress'] is None
    f.remount(False)
    planned = f.plan(*keys)['planProgress']
    blocker = planned.get('blocker')
    assert not blocker, planned
    f.remount(True)
    f.call(META, 'apply', failed=True)
    assert migoto_value(db) == 0


def late_mixed(f):
    apply_after_database_commit(f, lambda: f.remount(True))
    publishing = ('publishing', GAME)
    f.progress('status', publishing)
    f.progress('check', publishing)
    f.call(META, 'cancel', failed=True)


def mixed(f, late):
    # 已登记的活动配置卷仍可写，只让该卷下的 games 成为只读子挂载。
    entry = f.games / 'demo.conf'
    trusted = b'version=2\ngame_id=demo\nquality=trusted\n'
    entry.write_bytes(trusted)
    f.call()
    f.call('ui-migoto', 'save', data='{"enabled":true}')
    entry.write_bytes(trusted.replace(b'trusted', b'outside'))
    original = image(entry)
    db = f.config / 'ssmt4.sqlite3'
    disable_migoto(sqlite3.connect(db.as_uri() + '?mode=rw', uri=True))
    keys = [('config-game', 'demo'), ('migoto_global', '1')]
    prior = f.heads()
    f.plan(*keys)
    if late:
        late_mixed(f)
    else:
        early_mixed(f, keys, db)
    assert image(entry) == original and f.heads() == prior and not list(f.games.glob('.ssmt4-recovery-*'))
    f.remount(False)
    assert all(r['verified'] for r in f.progress('apply', SETTLED)) and migoto_value(db) == 1
    assert entry.read_bytes() == restored_game('demo')
    assert [image(p / entry.name) for p in f.games.glob('.ssmt4-recovery-*')] == [original]
    # 明确接受现场只切换可信头，不要求不被改写的业务目标可写。
    entry.write_bytes(original[1])
    f.remount(True)
    f.plan(keys[0], action='accept')
    accepted = image(entry)
    f.progress('apply', SETTLED)
    assert image(entry) == accepted


def fixed_layout(f):
    f.call()
    f.call(PREF, 'home-games', 'select', 'trusted')
    source = f.config / 'global.conf'
    source_before = image(source)
    control = f.index.parent.parent / 'locations'
    index = control / 'locations.json'
    trusted = json.loads(index.read_bytes())
    # 损坏的是固定索引而不是活动配置卷；两者的写权限单独变更。
    index.write_bytes(b'{invalid')
    damaged = image(index)
    heads = f.heads()
    subprocess.run(['mount', '--bind', control, control], check=True)
    attachment = mount_id(control)
    remount(control, attachment, True)
    report = f.reply(META, 'check')
    layout, = (r for r in report['items'] if r['source'] == 'trusted' and (r['kind'], r['key']) == ('layout', 'active'))
    assert 'restore' in layout['actions'], layout
    f.reply(META, 'plan', data=json.dumps({'reportId': report['reportId'], 'items': [{'id': layout['id'], 'action': 'restore'}]}))
    f.call(META, 'apply', failed=True)
    assert not any(row['verified'] for row in f.progress('status', ('queued', TARGET)))
    assert image(index) == damaged and f.heads() == heads and not list(control.glob('locations.before-recovery-*'))

    # 恢复只发布固定索引；候选配置卷只需身份可核验，在只读时照样可以恢复绑定。
    remount(control, attachment, False)
    f.remount(True)
    assert all(row['verified'] for row in f.progress('apply', SETTLED))
    assert json.loads(index.read_bytes())['active'] == trusted['active']
    assert [image(p / index.name) for p in control.glob('locations.before-recovery-*')] == [damaged]
    assert image(source) == source_before


if __name__ == '__main__':
    if sys.argv[1] == 'probe':
        kernel_probe(Path(sys.argv[2]))
        sys.exit(0)
    root, binary, parent_ns = sys.argv[1:]
    private_mount_namespace(parent_ns)
    global_settings(Fixture(Path(root) / 'global', binary, False))
    for phase in ('early', 'late'):
        mixed(Fixture(Path(root) / phase, binary, True), phase == 'late')
    fixed_layout(Fixture(Path(root) / 'layout', binary, False))
