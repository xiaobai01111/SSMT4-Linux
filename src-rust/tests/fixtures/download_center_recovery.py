"""在真实事务和解包边界杀进程；重启的是无屏障的生产宿主，不改写恢复状态。"""

from contextlib import ExitStack, contextmanager
from pathlib import Path
import fcntl
import os
import tomllib

from download_center_assets import default_asset
from download_center_cut import syscall_cut
from download_center_host import Host, ready_socket, until
from download_center_packages import fresh_archive, target
from download_center_removals import EVENTS, uninstall_cut
from download_center_upgrade import paused_recovery, rebuild

RELEASE = 'proton.ready'
COMPLETE = "BEFORE INSERT ON install_history WHEN NEW.phase='complete'"


def durable(fx, job):
    # 两层日志独立提交；先验证同一个十进制任务号，再判断两层阶段。
    upper, lower = fx.job(job), fx.transfer(job)
    assert upper['id'] == lower['key']['task'] == int(job)
    return upper['phase'], lower['phase']


def uncommitted(fx, job, release):
    # 同一读快照既不能看见安装登记，也不能看见已结束的业务历史。
    sql = ("SELECT (SELECT count(*) FROM managed_installations WHERE kind='proton' AND release_id=?),"
           "(SELECT count(*) FROM install_history WHERE job_id=?)")
    assert fx.query(sql, (release, job)) == (0, 0)


def archive_path(fx, job):
    return fresh_archive(fx, 'proton', job)


def pending_publish(fx, job):
    actual = target(fx, default_asset(RELEASE))
    receipt = tomllib.loads((actual / '.ssmt4-proton.toml').read_text())
    assert receipt['id'] == RELEASE and receipt['install_job'] == int(job)
    frozen = fx.job(job)
    assert frozen['release_id'] == frozen['release']['id'] == RELEASE
    assert durable(fx, job) == ('publishing', 'completed')
    uncommitted(fx, job, RELEASE)
    return actual.stat().st_ino


def stop_before_verification(fx, host, job):
    # 传输线程只写自己的日志。占住安装目录锁，就能让最后一块落盘而不进入校验。
    with exclusive_dir(fx.folder(job)):
        (fx.http / 'proton.first.release').touch()
        until(lambda: fx.transfer(job)['phase'] == 'completed')
        assert durable(fx, job) == ('downloading', 'completed')
        host.crash()


def checked_archive(done):
    # 冷恢复必须完整读完归档才可交付解包，不把下载完成量误当成校验量。
    scan = next(s['progress'] for s in done['stageHistory'] if s['stage'] == 'verifyingMedia')
    assert scan['entries'] == 1 and scan['bytes'] == scan['totalBytes'] == done['total'], scan


def archive_crash(fx):
    release = 'proton.first'
    with fx.host() as host:
        job = fx.partial(host, release)
        stop_before_verification(fx, host, job)
    traffic = fx.requests(release)
    # 空历史本身不能说明缓存正文有效；与真实来源逐字节对照后再重启复用。
    assert archive_path(fx, job).read_bytes() == (fx.http / 'proton.tar.gz').read_bytes()
    assert not fx.unpacked() and not target(fx, default_asset(release)).exists()
    uncommitted(fx, job, release)
    with fx.host() as host:
        checked_archive(host.phase(job, 'complete'))
        fx.installed(release, job)
    assert fx.requests(release) == traffic and len(fx.unpacked()) == 1


def before_rename(fx):
    actual = target(fx, default_asset(RELEASE))
    # 拦截指定新名字的系统调用入口；目录内已经有签名收据，但内核还没有执行改名。
    def publishing(call):
        return call.path_at(2, 3) == actual

    with syscall_cut('renameat2', publishing, lambda popen: fx.launch(popen=popen)) as (child, wait):
        host = Host(child, ready_socket(child.stdout))
        job = host.enqueue(RELEASE)
        wait()
        assert durable(fx, job) == ('publishing', 'completed')
        uncommitted(fx, job, RELEASE)
        stage, = map(Path, fx.unpacked())
        # 此包带一层 Fixture 包装目录，改名针对的是内层载荷，不是临时父目录。
        marker = stage / 'Fixture/.ssmt4-proton.toml'
        assert stage.parent == fx.folder(job) / 'Proton' and not actual.exists()
        assert tomllib.loads(marker.read_text())['install_job'] == int(job)
        # 将 HTTP 日志边界设在崩溃前，启动恢复自身若偷下第二份也会计入。
        traffic = fx.requests(RELEASE)
        host.crash()
    with fx.host() as host:
        host.phase(job, 'complete')
        fx.installed(RELEASE, job)
    assert fx.requests(RELEASE) == traffic and not fx.folder(job).exists()
    assert list(actual.parent.iterdir()) == [actual]


def after_rename(fx):
    with fx.host(checkpoint=True) as host, fx.trigger(COMPLETE):
        job = host.enqueue(RELEASE)
        until((fx.home / 'checkpoint.reached').exists)
        host.crash()
    inode = pending_publish(fx, job)
    traffic, calls = fx.requests(RELEASE), fx.unpacked()
    assert len(calls) == 1
    # 取走归档，恢复不得重下或重解，只能用同一棵已发布目录补记安装和历史。
    archive_path(fx, job).unlink()
    with fx.host() as host:
        host.phase(job, 'complete')
        assert inode == fx.installed(RELEASE, job)
    assert (traffic, calls) == (fx.requests(RELEASE), fx.unpacked())


def extraction_crash(fx):
    hold = fx.home / 'hold-extract'
    hold.touch()
    with fx.host() as host:
        job = host.enqueue(RELEASE)
        # 取到真实条目计数再杀；仅见到 extracting 还不能证明有临时树待清理。
        until(lambda: host.value('get', jobId=job)['processedEntries'] == 3)
        host.crash()
    assert durable(fx, job) == ('extracting', 'completed')
    # 日志给出解包器实际的 cwd，可区分重试是否复用了半成品甚至直接签收旧树。
    abandoned, = fx.unpacked()
    traffic = fx.requests(RELEASE)
    hold.unlink()
    # 第二轮在第一项前停住，可验证进度从零开始、旧工作树没有被复用。
    start = fx.home / 'hold-start'
    start.touch()
    with fx.host() as host:
        calls = until(fx.unpacked, lambda paths: len(paths) == 2)
        assert host.phase(job, 'extracting')['processedEntries'] == 0
        assert calls[1] != abandoned and not (fx.home / abandoned).exists()
        start.unlink()
        host.phase(job, 'complete')
        fx.installed(RELEASE, job)
    assert fx.requests(RELEASE) == traffic


def transient_failure(fx):
    (fx.home / 'fail-commit').touch()
    with fx.host(checkpoint=True) as host:
        with fx.trigger(COMPLETE):
            job = host.enqueue(RELEASE)
            until((fx.home / 'checkpoint.reached').exists)
            inode = pending_publish(fx, job)
            assert archive_path(fx, job).is_file() and len(fx.unpacked()) == 1
            before = fx.requests(RELEASE), fx.unpacked()
        # 此次不重启。撤走失败探针后，同一个 worker 应自行退避重试，而不是向 UI 报失败。
        host.phase(job, 'complete')
        assert fx.installed(RELEASE, job) == inode
        assert before == (fx.requests(RELEASE), fx.unpacked())


@contextmanager
def exclusive_dir(work):
    # flock 随最后一个文件描述符关闭而释放；异常退出也不能阻塞下一个宿主。
    with ExitStack() as held:
        fd = os.open(work, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        held.callback(os.close, fd)
        fcntl.flock(fd, fcntl.LOCK_EX)
        yield


def contention(fx):
    old = fx.root / 'proton/legacy'
    old.mkdir(parents=True)
    inode = old.stat().st_ino
    manual = old.parent / 'personal'
    manual.write_bytes(b'user')
    unknown = old.parent / '.install-job-987'
    unknown.mkdir(mode=0o700)
    original = unknown.stat()
    migrated = fx.root / 'Proton/Retired/old'
    # 先放入合法 V11 收据。宿主取得锁后必须把它迁入新路径，不能只消费排队项。
    (old / '.ssmt4-proton.toml').write_text('id="legacy"\nversion="old"\nfamily="Retired"\n')
    # 首扫拿不到锁仍可启动、接单、完成其他类别，并在不要求用户解锁的情况下正常关闭。
    with exclusive_dir(old.parent), fx.host() as host:
        job = host.enqueue(RELEASE)
        other = host.enqueue('dxvk.ready')
        host.phase(other, 'complete')
        assert not fx.requests(RELEASE)
        assert old.exists()
        assert 'legacy' not in fx.local('proton')
    with fx.host() as host:
        host.phase(job, 'complete')
        fx.installed(RELEASE, job)
        assert fx.local('proton')['legacy']['path'] == str(migrated)
        # 保留 inode 证明只是迁移原树，而非争锁期间重新安装同一个标签。
        assert not old.exists()
        assert migrated.stat().st_ino == inode
        wait_for_unlock(fx, host)
    # 空的仿冒目录没有任何任务或父 inode 绑定，也不能当成已结束任务搬走。
    assert set(old.parent.iterdir()) == {manual, unknown}
    assert manual.read_bytes() == b'user'
    retained = unknown.stat()
    assert os.path.samestat(original, retained)
    assert not (fx.root / 'work').exists()


def wait_for_unlock(fx, host):
    # 工人已经启动并领取任务；短暂 WouldBlock 不能把 downloading 变为 failed。
    release = 'proton.first'
    with exclusive_dir(fx.root / 'Proton'):
        waiting = host.enqueue(release)
        host.phase(waiting, 'downloading')
        assert not fx.requests(release)
    (fx.http / f'{release}.release').touch()
    host.phase(waiting, 'complete')
    fx.installed(release, waiting)


def replaced_old_root(fx):
    old = fx.root / 'dxvk'
    old.mkdir(mode=0o700)
    marker = old / 'personal'
    marker.touch()
    with fx.host() as host:
        with fx.before_extract(host, 'dxvk.ready') as job:
            marker.unlink()
            detached = old.rename(fx.home / 'detached-dxvk')
            old.mkdir(mode=0o700)
            # 两个目录都空，但同名目录不再是工人原先加锁的 inode。
            replacement = old.stat()
        host.phase(job, 'failed')
    # 退出进程后再断言；仅看到终态不保证原锁的析构已经结束。
    remaining = old.stat()
    assert os.path.samestat(replacement, remaining)
    assert not list(old.iterdir()) and not list(detached.iterdir())


def rebound(fx):
    replaced_old_root(fx)
    with fx.host() as host:
        with fx.before_extract(host, RELEASE) as job:
            # 只换绑中间层，job.json 仍可写入拒绝回执；链接甚至指向原本的同一个 inode。
            work = fx.folder(job) / 'Proton'
            detached = work.rename(fx.home / 'detached-stage')
            work.symlink_to(detached, target_is_directory=True)
        assert host.phase(job, 'failed')['error']
        assert not target(fx, default_asset(RELEASE)).exists()
        assert work.is_symlink() and work.readlink() == detached
        assert (detached / Path(fx.unpacked()[-1]).name / 'Fixture/proton').is_file()


def crash_points(fx, case):
    if case in EVENTS:
        return uninstall_cut(fx, case)
    cases = {'verifying': archive_crash, 'before-rename': before_rename, 'complete': after_rename,
             'extracting': extraction_crash, 'retry': transient_failure, 'contention': contention,
             'rebound': rebound, 'paused-recovery': paused_recovery, 'rebuild': rebuild}
    return cases[case](fx)
