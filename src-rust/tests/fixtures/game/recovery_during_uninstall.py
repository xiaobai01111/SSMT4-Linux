"""在真实游戏本体隔离前验证已确认的元数据还原不会与卸载并发或借旧安装写回。"""
from hashlib import sha256

from game.cases import enqueue, installed
from game.maintenance import assert_uninstalled, hidden_receipt, history_ids, manage
from game.recovery_concurrency import assert_busy, initialize, native, queue, reject_apply
from game.relocation import storage
from game.rules import change_rules
from game.seed import FOLDER, GAME, TREE, seed
from support.cut import syscall_cut
from support.host import Host, ready_socket, until

KIND = 'game-config-file'
SETTINGS = 'video.ini'
TRUSTED = b'\xef\xbb\xbf[display]\r\nquality = high\r\n'
EDITED = b'[display]\nquality = low\n'
STALE = '报告已过期，请重新校验并选择'


def file_stamp(path):
    # 记录 ctime 是为了发现同一个 inode 在还原中被重写，而不只是检查字节。
    info = path.stat()
    return info.st_ino, info.st_ctime_ns, path.read_bytes()


def install(fx):
    with fx.host() as host:
        job = enqueue(host)
        host.phase(job, 'complete')
        installed(fx, job, TREE)
        until(lambda: fx.retired(job))
        assert history_ids(host) == [job]
        # 移除公共历史后，后续卸载只能靠原登记定位任务，不能重新显示旧记录。
        host.value('clearHistory')
    return job


def prepare_recovery(fx, task):
    target = task / FOLDER / SETTINGS
    sentinel = task / 'Prefix' / 'keep.sav'
    sentinel.write_bytes(b'private progress')
    # Prefix 保存的是不在本次还原授权内的玩家文件，卸载后也必须保留。
    sentinel.chmod(0o600)
    target.write_bytes(TRUSTED)
    item = KIND, f'{GAME}/{task.name}/game/{SETTINGS}'
    queue(fx, item, action='accept')
    native(fx, 'ui-metadata', 'apply')
    # 可信对象的身份和字节也应保留；原地修改目标只制造待还原差异。
    backup = fx.root / 'Metadata' / 'objects' / sha256(TRUSTED).hexdigest()
    assert backup.read_bytes() == TRUSTED
    target.write_bytes(EDITED)
    queue(fx, item)
    return target, (backup, sentinel)


def interrupt(fx, target, check_protected):
    body = target.parent
    task = body.parent
    job = task.name
    original = file_stamp(target)

    # 只有原游戏正文改名到同任务内的隔离路径才是我们要观察的切点。
    def before_isolation(call):
        if call.path_at(0, 1) != body:
            return False
        dest = call.path_at(2, 3)
        if dest.parent == task and dest.name.startswith('.ssmt4-remove-'):
            return dest
        return False

    # 卸载意图已提交，但还原所确认的文件仍在原名下；此时必须由租约拒绝写入。
    with syscall_cut('renameat2', before_isolation, fx.launch) as (child, hit):
        host = Host(child, ready_socket(child.stdout))
        accepted = host.value('uninstallGame', gameId=GAME, jobId=job)
        assert (accepted['jobId'], accepted['phase']) == (job, 'running'), accepted
        isolated = hit()
        assert fx.query('SELECT phase FROM game_removals WHERE job_id=?', (job,)) == ('prepared',)
        assert not isolated.exists() and file_stamp(target) == original
        assert_busy(fx)
        assert not isolated.exists() and file_stamp(target) == original
        check_protected()
        host.crash()
    return isolated, original


def complete_uninstall(fx, target, original):
    job = target.parent.parent.name
    with fx.host() as host:
        interrupted = host.value('gameStatus', gameId=GAME)['maintenance']
        assert (interrupted['jobId'], interrupted['action'], interrupted['phase']) == (job, 'uninstall', 'interrupted'), interrupted
        # 重启先暴露中断，调用方要显式继续；不能由恢复检查顺带删除原件。
        assert file_stamp(target) == original
        done = manage(host, job, 'uninstallGame')
        assert done['phase'] == 'complete', done
        assert_uninstalled(host)


def verify_stale_plan(fx, target):
    body = target.parent
    job = body.parent.name

    # 先测试正文完全不存在时的旧计划，再制造一个同名的新目录作对照。
    reject_apply(fx, STALE)
    assert not body.exists()
    # 复用同名路径和确认时的现场内容，仍不是刚才被卸载的安装。
    body.mkdir(exist_ok=False)
    target.write_bytes(EDITED)
    replacement = file_stamp(target)
    reject_apply(fx, STALE)
    with fx.host() as host:
        assert_uninstalled(host)
        hidden_receipt(host.value('get', jobId=job), job)
        assert not history_ids(host)
        assert not host.value('list', scope='active')['items']
    # 即使新目录可读，旧计划也没有权限写入它或恢复旧任务的公共历史。
    assert file_stamp(target) == replacement


def run(fx):
    seed(fx)
    change_rules(fx, f'\n[[recovery_files]]\nscope = "game"\npath = "{SETTINGS}"\n')
    # 启动和计划都使用同一业务库，只有真实卸载宿主负责隔离游戏正文。
    storage(fx, ['storage-bootstrap'])
    initialize(fx)
    job = install(fx)
    target, protected = prepare_recovery(fx, fx.root / 'Game' / job)
    before = tuple(map(file_stamp, protected))

    def check_protected():
        # ctime 与 inode 一起排除先删除文件、再用相同字节重建的实现。
        assert tuple(map(file_stamp, protected)) == before

    isolated, original = interrupt(fx, target, check_protected)
    complete_uninstall(fx, target, original)
    assert not target.parent.exists() and not isolated.exists()
    verify_stale_plan(fx, target)
    check_protected()
