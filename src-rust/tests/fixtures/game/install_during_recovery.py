"""真实还原持有业务库写事务时启动安装宿主。以内核锁等待关系作为竞争证据。"""
from pathlib import Path
import signal
import subprocess

from download.seed import environment
from game.recovery_concurrency import initialize, native, profile_name, profile_plan
from game.seed import GAME, TREE, seed
from support.cut import syscall_cut
from support.host import Host, ready_socket, until


def waiting_for(holder, waiter):
    # 同一把锁的持有者和等待者共享编号；进程存在、未就绪或耗时均不能证明排队。
    locks = [line.split() for line in Path('/proc/locks').read_text().splitlines()]
    holder_id, waiter_id = str(holder), str(waiter)
    held = {r[0] for r in locks if r[1:5] == ['FLOCK', 'ADVISORY', 'WRITE', holder_id]}
    return any(r[0] in held and r[1:4] == ['->', 'FLOCK', 'ADVISORY'] and r[5] == waiter_id for r in locks)


def install_with_host(fx, child, installed):
    host = Host(child, ready_socket(child.stdout))
    assert profile_name(fx) == 'confirmed' and native(fx, 'ui-metadata', 'status')['pending']
    job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='split')['jobId']
    with child.stdin:
        host.phase(job, 'complete')
        installed(fx, job, TREE)
    # 正常退出也是断言的一部分，不能靠清理阶段的强杀替代。
    assert child.wait(timeout=15) == 0
    return job


def install_after_crash(fx, recovery, installed):
    with fx.launch() as child:
        try:
            # 子进程必须先确实进入内核等待队列，再终止持锁进程。
            until(lambda: waiting_for(recovery.pid, child.pid))
            assert fx.query('SELECT count(*) FROM download_tasks') == (0,)
            assert fx.query('SELECT count(*) FROM game_installations') == (0,)
            assert fx.query('SELECT count(*) FROM metadata_recovery_commit') == (0,)
            # 保全完成前终止还原，不能给未提交的业务行签发回执；已经排队的宿主才可进入。
            recovery.kill()
            assert recovery.communicate(timeout=5)[0] == b'' and recovery.returncode == -signal.SIGKILL
            return install_with_host(fx, child, installed)
        finally:
            child.kill()


def run(fx, installed):
    seed(fx)
    initialize(fx)
    profile_plan(fx)

    def before_backup_sync(call):
        directory = call.fd_path(0)
        if directory.name != 'original' or directory.parent.parent != fx.database.parent:
            return False
        if directory.parent.name.startswith('.ssmt4-recovery-db-'):
            return directory / fx.database.name
        return False

    def launch(popen):
        return popen([fx.binary, 'ui-metadata', 'apply'], cwd=fx.home, env=environment(fx.home), stdout=subprocess.PIPE)

    # 只截住配置库原件的保全，不把启动或普通资源刷盘当成恢复切点。
    with syscall_cut('fsync', before_backup_sync, launch) as (recovery, hit):
        backup = hit()
        assert backup.is_file() and profile_name(fx) == 'confirmed'
        job = install_after_crash(fx, recovery, installed)
    # 安装正常完成不代表旧的还原已经执行；只有原计划的持久回执可以结算它。
    assert profile_name(fx) == 'confirmed'
    result = native(fx, 'ui-metadata', 'apply')
    assert not result['pending'] and result['planProgress']['phase'] == 'settled'
    assert profile_name(fx) == 'trusted' and fx.query('SELECT count(*) FROM metadata_recovery_commit') == (1,)
    installed(fx, job, TREE)
