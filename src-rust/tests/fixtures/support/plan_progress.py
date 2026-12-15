"""在独立普通恢复助手的真实边界停机；跨卷用例还让原进程遇到目标故障。"""
from dataclasses import InitVar, dataclass
from functools import partial
import fcntl
import hashlib
import json
import os
from pathlib import Path
import select
import signal
import sqlite3
import subprocess
import sys
from typing import NamedTuple

from . import trace
from .cut import syscall_cut
from .readonly_mount import (
    DROP, GAME, META, MIGOTO_ENABLED, directory_fd, disable_migoto, image,
    managed_child, mount_id, outside_selection, private_mount_namespace, ro_query, tmpfs,
)

# 顺序也是恢复协议的一部分：先业务库，然后全局配置，最后游戏配置。
KEYS = (('migoto_global', '1'), ('config-home-games', 'global'), ('config-game', 'demo'))
VALUE = MIGOTO_ENABLED
COMMIT = 'SELECT token FROM metadata_recovery_commit'
UNVERIFIED = (False, False, False)
PARTIAL = (True, True, False)
VERIFIED = (True, True, True)


@dataclass(frozen=True)
class Progress:
    phase: str
    verified: tuple[bool, ...]
    blocker: str | None = None

    def check(self, report):
        # 阶段和条目顺序来自原授权；布尔向量不能靠重排或增删条目通过。
        actual = report['planProgress']
        assert actual['scope'] == 'items' and actual['phase'] == self.phase and actual.get('blocker') == self.blocker, actual
        assert report['pending'] == (self.phase != 'settled'), report
        assert ('settledAt' in actual) == (self.phase == 'settled'), actual
        assert actual['items'] == [dict(kind=kind, key=key, verified=done)
                                   for (kind, key), done in zip(KEYS, self.verified, strict=True)], actual


class Published(NamedTuple):
    # 结算和重复 apply 都不得更换已经发布的文件或之前的数据库保全件。
    configs: dict
    archives: tuple


@dataclass
class Mixed:
    home: Path
    binary: InitVar[str]
    cross_mount: InitVar[bool]

    def __post_init__(self, binary, cross_mount):
        home = self.home
        # 跨卷场景需由无能力宿主观察实际只读或权限错误。
        self.host = [*DROP, binary] if cross_mount else [binary]
        self.env = {'HOME': str(home), 'XDG_CONFIG_HOME': str(home / 'xdg'), 'PATH': os.environ['PATH'], 'LC_ALL': 'C'}
        app = home / '.SSMT4-Linux'
        # 活动业务库和恢复索引在不同目录；各自的同步停点用实际路径匹配。
        self.index = app / 'Metadata/index.sqlite3'
        self.config = app / 'config'
        self.db = self.config / 'ssmt4.sqlite3'
        self.global_entry = self.config / 'global.conf'
        self.game = self.config / 'games/demo.conf'
        home.mkdir(exist_ok=False)
        self.run('storage-bootstrap')
        self.game.parent.mkdir(parents=True, exist_ok=True)

    def run(self, *args, data='', failed=False):
        result = subprocess.run([*self.host, *args], input=data, text=True, capture_output=True,
                                cwd=self.home, env=self.env, timeout=15)
        assert result.returncode == int(failed), (args, result)
        # 故障须由宿主退出码报告，不能夹带会被调用者当作成功的 stdout。
        if failed:
            assert not result.stdout, (args, result)
        return result.stdout if not failed else result.stderr

    def reply(self, *args, data=''):
        return json.loads(self.run(META, *args, data=data))

    def setup(self):
        # 先登记历史令牌，验证恢复仅合并受管字段，并保留现场令牌。
        legacy = b'version=2\ngame_id=demo\napi_token=fixture-history\nquality=trusted\n'
        self.game.write_bytes(legacy)
        self.run()
        self.run('ui-migoto', 'save', data='{"enabled":true}')
        self.run('ui-preferences', 'home-games', 'select', 'trusted')
        self.run('ui-preferences', 'home-games', 'add', 'outside')
        self.trusted_global = self.global_entry.read_bytes()
        self.global_entry.write_bytes(outside_selection(self.trusted_global))
        # 只读登记不能转换旧原件，还原时的新候选须合并当前私有值。
        assert self.game.read_bytes() == legacy
        self.game.write_bytes(legacy.replace(b'fixture-history', b'fixture-current').replace(b'quality=trusted', b'quality=outside'))
        self.trusted_game = b'version = 3\ngame_id = "demo"\napi_token = "fixture-current"\nquality = "trusted"\n'
        self.old = {path: image(path) for path in (self.global_entry, self.game)}
        self.db_inode = self.db.stat().st_ino
        disable_migoto(sqlite3.connect(self.db.as_uri() + '?mode=rw', uri=True))
        self.heads = self.trusted_heads()
        # 保存正式计划返回的确认内容，重试时不重做选择。
        report = self.reply('check')
        rows = [row_for(report, key) for key in KEYS]
        assert all(row['state'] == 'changed' and 'restore' in row['actions'] for row in rows), rows
        request = {'reportId': report['reportId'], 'items': [{'id': row['id'], 'action': 'restore'} for row in rows]}
        queued = Progress('queued', UNVERIFIED)
        queued.check(self.reply('plan', data=json.dumps(request)))
        self.authorization = self.plan()
        # token 不是测试生成的数据，须从已确认的数据库恢复步骤中读取。
        self.token = self.authorization[0][-1]['databaseV1']['database']['commit']
        self.pending(queued)

    def plan(self):
        rows = ro_query(self.index, 'SELECT ordinal,id,kind,key,action,target,source FROM steps ORDER BY ordinal')
        choices = []
        for *choice, text in rows:
            source = json.loads(text)
            source.pop('config_stage', None)  # 只忽略追加的发布凭据，确认内容与前态必须原样保留。
            choices.append((*choice, source))
        return choices

    def trusted_heads(self):
        rows = ro_query(self.index, "SELECT kind,key,generation,current,previous FROM heads WHERE (kind,key) IN "
                                   "(('migoto_global','1'),('config-home-games','global'),('config-game','demo')) ORDER BY kind,key")
        assert len(rows) == len(KEYS), rows
        # 同一摘要需要读回真正的保全对象，不能只对比数据库指针。
        for _, _, _, current, previous in rows:
            for digest in filter(None, (current, previous)):
                assert hashlib.sha256((self.index.parent / 'objects' / digest).read_bytes()).hexdigest() == digest
        return rows

    def pending(self, expected):
        # status 用正式可写连接重开，先让 SQLite 自行回放被强杀时的事务日志。
        expected.check(self.reply('status'))
        report = self.reply('check')
        expected.check(report)
        assert self.plan() == self.authorization
        assert self.trusted_heads() == self.heads
        assert not ro_query(self.index, "SELECT value FROM state WHERE name='settledPlan'")
        return report

    def database(self, committed):
        # 现场主库仍是原 inode，提交标记只认可本次授权关联的令牌。
        assert self.db.stat().st_ino == self.db_inode
        assert ro_query(self.db, VALUE) == [(int(committed),)]
        assert ro_query(self.db, COMMIT) == ([(self.token,)] if committed else [])
        # 强杀前保全的副本可多于一份，但都必须是未提交的原始业务状态。
        archives = tuple(sorted(self.config.glob('.ssmt4-recovery-db-*/original/ssmt4.sqlite3')))
        assert all(ro_query(path, VALUE) == [(0,)] and ro_query(path, COMMIT) == [] for path in archives), archives
        return archives

    def archived(self, entry):
        archive, = (p for p in entry.parent.glob('.ssmt4-recovery-*') if (p / entry.name).exists())
        # 只有包含该原文件的保全目录才是此步骤使用的保全件。
        assert archive.stat().st_mode & 0o777 == 0o700
        assert image(archive / entry.name) == self.old[entry]
        return archive

    def boundary(self, selection, fault=None):
        syscall, matches = selection

        def stop(call):
            path = matches(call)
            if path and fault is not None:
                fault(path)
                # 故障只改变临时现场；从同一入口继续，让助手自己执行回读和拒绝。
                trace.trace(trace.CONT, call.tid)
            return path

        def launch(popen):
            # 被观察助手继承同一隔离环境；不更换测试中的恢复入口。
            return popen([*self.host, META, 'apply'], cwd=self.home, env=self.env,
                         stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)

        # 无故障回调的用例在入口强杀；有回调的用例保持进程自行退出。
        with syscall_cut(syscall, stop, launch) as (child, hit):
            path = hit()
            killed = fault is None
            if killed:
                child.kill()
            stdout, stderr = child.communicate(timeout=10)
            assert (child.returncode, stdout) == (-signal.SIGKILL if killed else 1, ''), (syscall, stdout, stderr)
            return path, stderr

    def restart_blocked(self, reason, blocker):
        # 通过原生会话触发启动恢复，再从同一索引观察失败报告。
        with managed_child([*self.host, 'metadata-session'], cwd=self.home, env=self.env,
                           stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as child:
            assert select.select([child.stdout], [], [], 15)[0], '启动会话未发送首帧'
            startup = json.loads(child.stdout.readline())
            assert startup['mode'] == 'recovery', startup
            # 关闭会重做纯观察；在窗口仍开着的原生会话读取本轮恢复失败。
            report = self.reply('status')
            Progress('publishing', PARTIAL, blocker).check(report)
            row = row_for(report, ('recovery-plan', 'pending'))
            assert reason in row['reason'], (reason, row)
            out, err = child.communicate(input='closed\n', timeout=10)
            assert (child.returncode, out) == (0, ''), (out, err)

    def published_read(self, call):
        if call.path_at(0, 1) != self.game:
            return False
        if not self.game.exists() or self.game.stat().st_ino == self.old[self.game][0]:
            return False
        # 入口命中时，身份和散列凭据必须已持久化，但索引中的该步骤还未完成。
        archive = self.archived(self.game)
        assert not (archive / 'candidate').exists() and self.game.read_bytes() == self.trusted_game
        source, = ro_query(self.index, "SELECT source FROM steps WHERE kind='config-game' AND done=0")
        ticket = json.loads(source[0])['config_stage']
        assert archive.name == '.ssmt4-recovery-' + ticket['token']
        assert hashlib.sha256(self.trusted_game).hexdigest() == ticket['after']['digest']
        assert ticket['after']['mark']['identity'][:2] == [self.game.stat().st_dev, self.game.stat().st_ino]
        return self.game

    def settled(self, report, published):
        Progress('settled', VERIFIED).check(report)
        for key in KEYS:
            row = row_for(report, key)
            assert row['state'] == 'consistent', row
        assert {entry: image(entry) for entry in self.old} == published.configs
        assert self.database(True) == published.archives
        for entry in self.old:
            self.archived(entry)
        assert ro_query(self.index, 'SELECT id FROM steps') == []
        assert self.trusted_heads() == self.heads
        # 自动重试不得再次归档或替换文件，结算收据也必须稳定。
        assert self.reply('apply')['planProgress'] == report['planProgress']
        assert {entry: image(entry) for entry in self.old} == published.configs and self.database(True) == published.archives


def row_for(report, key):
    row, = (r for r in report['items'] if (r['kind'], r['key']) == key and r['source'] == 'trusted')
    return row


def publish_candidate(f):
    def before_publish(call):
        if call.path_at(2, 3) != f.game:
            return False
        candidate = call.path_at(0, 1)
        assert call.args[4] == 1 and candidate.name == 'candidate'
        return candidate

    # 原件已保全、该项候选已落盘，但尚未把候选改名为活动配置。
    candidate, _ = f.boundary(('renameat2', before_publish))
    assert not f.game.exists() and candidate.parent == f.archived(f.game)
    assert candidate.read_bytes() == f.trusted_game
    return image(candidate)


def final_sync(f, call):
    if call.fd_path(0) != f.index:
        return False
    # 索引可能在别的阶段同步；只有对象锁仍被握住才是待测结算事务。
    with directory_fd(f.index.parent / 'objects') as fd:
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            return f.index
    return False


def crashed(f):
    f.setup()
    # 已持久化批次意图，但业务库正要同步原件所在目录，尚未提交所选行。
    f.boundary(('fsync', lambda call: f.config if call.fd_path(0) == f.config else False))
    f.pending(Progress('publishing', UNVERIFIED))
    staged_db, = f.database(False)
    assert all(image(entry) == original for entry, original in f.old.items())

    staged_game = publish_candidate(f)
    f.pending(Progress('publishing', PARTIAL))
    archives = f.database(True)
    assert len(archives) == 2 and staged_db in archives  # 被杀的未提交事务和实际提交各保全一份。
    restored_global = image(f.global_entry)
    assert restored_global[0] != f.old[f.global_entry][0] and restored_global[1] == f.trusted_global
    f.archived(f.global_entry)
    f.run(META, 'cancel', failed=True)

    # 同一候选已完成改名和目录同步，此时还没有读回活动文件。
    f.boundary(('openat', f.published_read))
    assert image(f.game) == staged_game
    f.pending(Progress('publishing', PARTIAL))

    # 最后一项 done 已提交；结算事务同步索引主库时仍持对象锁，回滚日志尚未销毁。
    f.boundary(('fsync', partial(final_sync, f)))
    f.pending(Progress('settling', VERIFIED))
    assert image(f.game) == staged_game and f.database(True) == archives

    # 最终事务已提交、但调用者没收到 stdout；重开应读到同一份持久回执。
    f.boundary(('write', lambda call: f.index if call.args[0] == 1 else False))
    f.run()
    f.settled(f.reply('status'), Published({f.global_entry: restored_global, f.game: staged_game}, archives))


@dataclass
class CrossMountFault:
    fixture: Mixed
    mode: str
    volume: bytes

    def readonly(self):
        f = self.fixture
        entry = f.game
        # 仅在全局配置已恢复之后才阻断游戏目录，不影响先前提交的数据库。
        def before_game(call):
            if call.args[1] != fcntl.LOCK_EX or call.fd_path(0) != f.config:
                return False
            return entry.parent if f.global_entry.read_bytes() == f.trusted_global else False

        def readonly(path):
            # 回调只改变当前测试卷；原助手在原系统调用入口继续。
            subprocess.run(['mount', '-o', 'remount,ro', path], check=True)
            assert mount_id(path) == self.volume and os.statvfs(path).f_flag & os.ST_RDONLY

        _, failure = f.boundary(('flock', before_game), readonly)
        assert image(entry) == f.old[entry] and not list(entry.parent.glob('.ssmt4-recovery-*'))
        return failure, '游戏配置目录以只读方式挂载'

    def published(self):
        f = self.fixture
        entry = f.game
        if self.mode == 'unreadable':
            # 权限故障发生在改名之后，不能把未发布的旧 inode 误当作被阻断候选。
            _, failure = f.boundary(('openat', f.published_read), lambda path: path.chmod(0))
            assert entry.stat().st_ino != self.original.st_ino and entry.stat().st_mode & 0o777 == 0
            self.failed_inode = entry.stat().st_ino
            f.archived(entry)
            return failure, 'Permission denied'
        self.wrong = f.trusted_game.replace(b'quality = "trusted"', b'quality = "another"')
        assert self.wrong != f.trusted_game and len(self.wrong) == len(f.trusted_game)

        def edit(path):
            # 时间戳保持不变，必须由内容回读而非时间戳变化检测到替换。
            mark = path.stat()
            path.write_bytes(self.wrong)
            os.utime(path, ns=(mark.st_atime_ns, mark.st_mtime_ns))

        _, failure = f.boundary(('openat', f.published_read), edit)
        self.failed_inode, value = image(entry)
        assert self.failed_inode != self.original.st_ino and value == self.wrong
        f.archived(entry)
        return failure, '报告已过期'

    def check_report(self, report):
        if self.mode == 'semantic':
            row = row_for(report, KEYS[-1])
            assert row['state'] == 'changed' and row['fields'] == ['fields.quality'], row
        elif self.mode == 'unreadable':
            row = row_for(report, KEYS[-1])
            assert row['state'] == 'unavailable' and 'permission denied' in row['reason'].lower(), row

    def repair(self):
        f = self.fixture
        entry = f.game
        # 原计划只从人工复原的现场继续，不应另造 inode 或绕过读回。
        if self.mode == 'readonly':
            subprocess.run(['mount', '-o', 'remount,rw', entry.parent], check=True)
            assert mount_id(entry) == self.volume and image(entry) == f.old[entry]
            assert not list(entry.parent.glob('.ssmt4-recovery-*'))
        elif self.mode == 'unreadable':
            assert entry.stat().st_ino == self.failed_inode and entry.stat().st_mode & 0o777 == 0
            entry.chmod(0o600)
        else:
            assert image(entry) == (self.failed_inode, self.wrong)
            mark = entry.stat()
            entry.write_bytes(f.trusted_game)
            os.utime(entry, ns=(mark.st_atime_ns, mark.st_mtime_ns))

    def apply(self):
        f = self.fixture
        entry = f.game
        if self.mode == 'readonly':
            # 只读阻断时尚未发布；解除后由正常 apply 换上候选件。
            settled = f.reply('apply')
            game_image = image(entry)
            assert game_image[0] != self.original.st_ino and game_image[1] == f.trusted_game
            return settled, game_image
        game_image = image(entry)
        assert game_image == (self.failed_inode, f.trusted_game)
        return f.reply('apply'), game_image


def cross_mount_failure(f, mode, volume):
    f.setup()
    entry = f.game
    # 比较设备与挂载身份，确保真正跨卷而不是同一卷内的普通目录。
    assert entry.stat().st_dev != f.db.stat().st_dev and mount_id(entry) != mount_id(f.db)
    fault = CrossMountFault(f, mode, volume)
    fault.original = entry.stat()
    blocker = GAME if mode == 'readonly' else None
    failure, reason = fault.readonly() if mode == 'readonly' else fault.published()
    assert reason in failure, failure
    restored_global = image(f.global_entry)
    assert restored_global[0] != f.old[f.global_entry][0] and restored_global[1] == f.trusted_global
    f.archived(f.global_entry)
    archives = f.database(True)
    assert len(archives) == 1
    expected = Progress('publishing', PARTIAL, blocker)
    fault.check_report(f.pending(expected))
    f.run(META, 'cancel', failed=True)
    # 重开也要报告阻断，不能重新选择、覆盖现场或把别卷的成功冒充整批成功。
    retry_reason = '报告已过期' if mode == 'unreadable' else reason
    f.restart_blocked(retry_reason, blocker)
    assert retry_reason in f.run(META, 'apply', failed=True)
    f.pending(expected)
    assert f.database(True) == archives
    fault.repair()
    settled, game_image = fault.apply()
    f.settled(settled, Published({f.global_entry: restored_global, entry: game_image}, archives))


if __name__ == '__main__':
    root, binary, *parent_ns = sys.argv[1:]
    if not parent_ns:
        crashed(Mixed(Path(root) / 'killed', binary, False))
    else:
        private_mount_namespace(parent_ns[0])
        for mode in ('semantic', 'unreadable', 'readonly'):
            fixture = Mixed(Path(root) / mode, binary, True)
            games = fixture.game.parent
            with tmpfs(games, 'size=1m,mode=0700'):
                cross_mount_failure(fixture, mode, mount_id(games))
