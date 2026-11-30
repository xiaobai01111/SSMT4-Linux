"""在已经完成登记的一次成员日志隔离中强杀生产宿主，保留原文件和同名替代物做对照。"""
from pathlib import Path
from tempfile import TemporaryDirectory
import sys

from cache_game_scan import PARTS, durable_plan
from download_center_cut import syscall_cut
from download_center_host import Fixture, Host, ready_socket, serving, until
from game_install_cases import enqueue
from game_install_maintenance import manage
from game_install_seed import TREE, seed


def interrupt(fixture):
    captured = []
    def before_unlink(call):
        # 只拦已进入本次退役隔离目录的原件，不拦 SQLite 的临时文件。
        target = call.path_at(0, 1)
        if not target.parent.name.startswith('.game-retire-') or not target.is_file():
            return False
        captured.append(target)
        return True
    with syscall_cut('unlinkat', before_unlink, fixture.launch) as (child, hit):
        host = Host(child, ready_socket(child.stdout))
        job = enqueue(host, 'split')
        hit()
        # 真实成功历史和长期校验依据都应先于第一个破坏性系统调用。
        assert fixture.query("SELECT phase FROM install_history WHERE job_id=?", (job,)) == ('complete',)
        assert fixture.game(job)['settled'] and durable_plan(fixture, job)
        host.crash()
    return job, captured[0]


def scenario(fixture):
    seed(fixture)
    job, isolated = interrupt(fixture)
    folder = fixture.folder(job)
    # 原件已隔离但未解绑。尚未处理的日志换入独立 inode，不可凭相同的内容删除它。
    logs = list((folder / 'transfers').glob('*/retry*.json'))
    original = logs[-1]
    # 移走原件并保留它，排除文件系统恰好复用刚释放 inode 的可能。
    body = original.read_bytes()
    moved = original.rename(fixture.home / 'displaced.json')
    original.write_bytes(body)
    unknown = original.with_name('user.json')
    unknown.write_bytes(b'leave alone')
    media = [folder / '游戏资源/媒体' / name for name in PARTS]
    before = {part: part.read_bytes() for part in media}
    with fixture.host() as host:
        host.phase(job, 'complete')
        until(lambda: fixture.retired(job))
        assert not isolated.exists() and not (folder / 'deploy.json').exists()
        assert original.read_bytes() == moved.read_bytes() == body and unknown.read_bytes() == b'leave alone'
        assert not list((folder / 'transfers').glob('*/request.json'))
        # 重放只回收过程文件；分卷的内容和安装校验结果必须保持不变。
        assert {part: part.read_bytes() for part in media} == before
        verified = manage(host, job, 'verifyGame')
        assert verified['phase'] == 'complete' and verified['verifiedFiles'] == len(TREE), verified
    # 第二次重启不解析已退役的同名日志，也不使用旧任务号重新授权删除。
    original.write_bytes(b'foreign, not JSON')
    with fixture.host() as host:
        host.phase(job, 'complete')
        assert original.read_bytes() == b'foreign, not JSON' and unknown.is_file()


if __name__ == '__main__':
    with TemporaryDirectory(prefix='game-retirement-') as tmp:
        # seccomp 屏障只附在隔离宿主，不能触碰实际安装或日常下载。
        base = Path(tmp)
        http = base / 'http'
        http.mkdir(mode=0o700)
        with serving(http):
            scenario(Fixture(Path(sys.argv[1]).resolve(), base / 'home', http))
