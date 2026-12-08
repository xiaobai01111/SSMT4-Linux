"""在已隔离的原件里实际删掉一部分文件后强杀，重开同一宿主完成原卸载。"""
from dataclasses import dataclass
from pathlib import Path

from game.maintenance import history_ids, install, manage
from game.seed import FOLDER, GAME, seed
from support.cut import syscall_cut
from support.host import Fixture, Host, ready_socket, until


def install_twice(fx):
    with fx.host() as host:
        # 先保留一个已卸载任务的空间，检验新卸载不会清理上一轮的数据。
        earlier = install(host, 'split')
        until(lambda: fx.retired(earlier))
        assert manage(host, earlier, 'uninstallGame')['phase'] == 'complete'
        job = install(host, 'split')
        assert job != earlier
        until(lambda: fx.retired(job))
    return earlier, job


@dataclass
class PartialRemoval:
    fx: Fixture
    job: str
    task: Path
    body: Path
    chunks: Path
    original_inode: int

    @classmethod
    def for_job(cls, fx, job):
        task = fx.root / 'Game' / job
        body = task / FOLDER
        return cls(fx, job, task, body, body / 'recursive-test', body.stat().st_ino)

    def seed_evidence(self, earlier):
        # 子目录必须是本轮独占的新证据，不能沿用发行包中的同名文件。
        self.chunks.mkdir(exist_ok=False)
        for name in ('one', 'two', 'three'):
            (self.chunks / name).write_text(name)
        previous = self.task.parent / earlier
        log = self.fx.root / 'logs/Game' / self.job / 'container.log'
        protected = [self.task / 'Prefix/keep.sav', previous / 'Prefix/other.sav', log]
        for path in protected:
            path.parent.mkdir(parents=True, exist_ok=True)
            contents = path.name.encode()
            path.write_bytes(contents)
        # 即使库内有链接，递归清理也不能跨入上一份卸载保留的工作区。
        (self.body / 'other-workspace').symlink_to(protected[1].parent, target_is_directory=True)
        media = self.fx.folder(self.job) / '游戏资源/媒体'
        protected.extend(media / f'game.zip.00{i}' for i in (1, 2))
        self.protected = protected
        self.before = self.retained()

    def retained(self):
        # 包括缓存媒体在内，保留的文件不能用同样的字节重新创建。
        return [(path.stat().st_ino, path.read_bytes()) for path in self.protected]

    def halfway(self, call):
        target = call.path_at(0, 1)
        directory = target.parent
        quarantine = directory.parent
        # 过滤同一进程对缓存等其它目录的删除，不拦截无关的 unlinkat。
        if directory.name != self.chunks.name or quarantine.parent != self.task:
            return False
        if not quarantine.name.startswith('.ssmt4-remove-'):
            return False
        if target.is_file() and len(list(directory.iterdir())) == 2:
            return quarantine
        return False

    def intent(self):
        return self.fx.query('SELECT token,phase FROM game_removals WHERE job_id=?', (self.job,))

    def remaining_files(self, quarantine):
        return {p.name: p.read_bytes() for p in (quarantine / self.chunks.name).iterdir()}

    def interrupt(self):
        # 命中真实 unlinkat，只有隔离意图持久化之后才会删除该目录的成员。
        with syscall_cut('unlinkat', self.halfway, self.fx.launch) as (child, hit):
            host = Host(child, ready_socket(child.stdout))
            assert host.value('uninstallGame', gameId=GAME, jobId=self.job)['phase'] == 'running'
            self.hidden = hit()
            self.token, phase = self.intent()
            # 数据库意图的 token 必须指向系统调用实际访问的隔离树。
            assert phase == 'detached' and self.hidden == self.task / f'.ssmt4-remove-{self.token}'
            assert self.hidden.stat().st_ino == self.original_inode and not self.body.exists()
            self.remaining = self.remaining_files(self.hidden)
            assert len(self.remaining) == 2
            host.crash()

    def reject_replacement(self, host, location):
        quarantined = location == self.hidden
        parked = location.rename(self.task / 'held-original') if quarantined else None
        # 此处由夹具独占空出来的名字；若宿主抢先创建路径，应立刻失败。
        location.mkdir(exist_ok=False)
        marker = location / 'keep.txt'
        marker.write_bytes(b'not owned by this uninstall')
        refused = manage(host, self.job, 'uninstallGame')
        assert refused['phase'] == 'failed' and refused['error'], refused
        assert marker.read_bytes() == b'not owned by this uninstall' and self.retained() == self.before
        assert self.intent() == (self.token, 'detached')
        assert self.fx.query('SELECT job_id FROM game_installations WHERE game_id=?', (GAME,)) == (int(self.job),)
        # 原隔离树放回后仍须是同一个 inode，剩余成员也要保留到显式继续。
        kept = location.rename(self.task / ('kept-quarantine' if quarantined else 'kept-public'))
        original = parked.rename(self.hidden) if quarantined else self.hidden
        assert original.stat().st_ino == self.original_inode
        assert self.remaining_files(original) == self.remaining
        return kept

    def finish(self, earlier):
        with self.fx.host() as host:
            report = host.value('gameStatus', gameId=GAME)['maintenance']
            assert (report['jobId'], report['action'], report['phase']) == (self.job, 'uninstall', 'interrupted'), report
            # 分别复用公开名和隔离名；不可把任何同名目录当作上次获准清空的原树。
            kept = [self.reject_replacement(host, location) for location in (self.body, self.hidden)]
            assert manage(host, self.job, 'uninstallGame')['phase'] == 'complete'
            assert host.value('gameStatus', gameId=GAME)['installed'] is None
            assert self.fx.query('SELECT job_id FROM game_installations WHERE job_id=?', (self.job,)) is None
            assert self.intent() is None and not self.hidden.exists() and not self.body.exists()
            assert set(history_ids(host)) == {earlier, self.job}
            assert not host.value('list', scope='active')['items']
        assert self.retained() == self.before
        # 后续正常卸载只能处理已恢复的原树，不能清理两轮留下的替代目录。
        for path in kept:
            assert (path / 'keep.txt').read_bytes() == b'not owned by this uninstall'


def run(fx):
    seed(fx)
    earlier, job = install_twice(fx)
    removal = PartialRemoval.for_job(fx, job)
    removal.seed_evidence(earlier)
    removal.interrupt()
    removal.finish(earlier)
