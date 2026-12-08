"""安装错误应保留能定位的现场，不能把下载完毕、半个卷或替换的 inode 当作成功。"""

from contextlib import contextmanager
from stat import S_IMODE

from support.diagnostics import diagnostic_host, diagnostics
from support.host import until
from game.seed import ENTRY, GAME, TREE, release, seed


@contextmanager
def denied(node):
    mode = S_IMODE(node.stat().st_mode)
    node.chmod(0)
    try:
        # 断言内核真的拒绝了读取；仅写 chmod 不能证明宿主看到了 EACCES。
        try:
            stream = node.open('rb')
        except PermissionError:
            yield
        else:
            with stream:
                raise AssertionError('权限故障未生效，请使用无 DAC 绕过能力的账户运行')
    finally:
        node.chmod(mode)


def damaged(media, case):
    asset = media.asset((ENTRY, TREE[ENTRY]))
    if case == 'space':
        # 大于该文件系统能容纳的单一成员；预检在任何获取正文的请求之前失败。
        asset['size'] = (1 << 63) - 1
    else:
        # 真实服务器返回声明的长度，但不能通过成员 SHA-256；旧文件及来源不能因此被删除。
        asset['hash']['sha256'] = '0' * 64
    return [release(case, [asset], {'kind': 'files'})]


def failed_job(fx, host, job):
    # 文件树和登记两者均不可见；单查 UI 阶段无法区别半发布和真正失败。
    row = host.phase(job, 'failed')
    assert row['error'], row
    assert not (fx.root / 'Game' / job).exists()
    assert fx.query('SELECT count(*) FROM game_installations') == (0,)
    assert fx.query('SELECT phase FROM install_history WHERE job_id=?', (job,)) == ('failed',)


def rejection(fx, case):
    seed(fx, wizard=lambda media: damaged(media, case))
    with diagnostic_host(fx) as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality=case)['jobId']
        failed_job(fx, host, job)
    # 同一终态只记录一次，回执和会话使用相同的任务及游戏标识。
    errors = [r for r in diagnostics(fx, job) if r.get('phase') == 'failed']
    assert len(errors) == 1 and errors[0]['gameId'] == GAME and errors[0]['cause'], errors
    if case == 'space':
        traffic = fx.http / 'requests.jsonl'
        assert not traffic.exists() or not traffic.read_text(), '空间预检失败后仍向来源发起了请求'


def altered(fx):
    seed(fx, gate=True)
    with fx.host() as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='tree')['jobId']
        until((fx.http / 'body.reached').exists)
        member = fx.folder(job) / '游戏资源' / ENTRY
        until(member.is_file)
        # 用同样长度的不同 inode 换掉已经完成的成员。不能凭另一个成员的成功覆盖这个错误。
        retained = member.rename(member.with_suffix('.old'))
        member.write_bytes(b'X' * len(TREE[ENTRY]))
        (fx.http / 'body.release').touch()
        failed_job(fx, host, job)
        assert retained.read_bytes() == TREE[ENTRY]


def locked_target(fx):
    seed(fx, gate=True)
    with fx.host() as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='tree')['jobId']
        until((fx.http / 'body.reached').exists)
        parent = fx.root / 'Game'
        # 只改变临时 HOME 的目录权限；finally 恢复权限，失败用例也能收回夹具。
        parent.chmod(0o500)
        try:
            (fx.http / 'body.release').touch()
            failed_job(fx, host, job)
        finally:
            parent.chmod(0o700)
