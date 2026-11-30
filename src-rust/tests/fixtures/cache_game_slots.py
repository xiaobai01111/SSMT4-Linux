"""已结算游戏的空槽能清理，非空目录、越界序号及链接保留。"""

from pathlib import Path
from tempfile import TemporaryDirectory
import sys

from cache_auto_clean import prepared
from cache_manual_clean import completed, confirm_and_rescan
from cache_space_scan import start
from download_center_host import Fixture, serving
from game_install_cases import installed
from game_install_seed import TREE, seed


SOURCE = 'game_install'
POLICY = dict(enabled=False, limitGiB=20, retentionDays=0, onStartup=False)


def clean_mixed(host, slots):
    scan, _ = start(host)
    # 两个分卷和两个已退役空槽同批提交；槽位不能计入文件数。
    preview = host.value('cachePreview', scanId=scan, mode='allUnused', source=SOURCE)
    assert (preview['items'], preview['files']) == (4, 2), preview
    changed = slots / '0' / 'do-not-delete'
    assert changed.write_bytes(b'keep') == 4
    # 修改发生在确认之前，仍须保留原槽及其中新写入的文件。
    confirm_and_rescan(host, (preview['previewId'], scan), (4, 4, 3, 1, 0))
    assert changed.read_bytes() == b'keep'
    assert not (slots / '1').exists()
    # 去掉哨兵只发生在夹具里；生产代码不得递归消耗这个文件。
    changed.unlink()


def clean_directory_only(host, slots, outside):
    # 同号链接在任务之外有真实目标；零填充名称及越界序号不属于计划。
    linked = slots / '1'
    linked.symlink_to(outside, target_is_directory=True)
    aliases = [slots / '00', slots / '2']
    for path in aliases:
        path.mkdir(mode=0o700)
    scan, _ = start(host)
    summary = host.value('cacheSummary', scanId=scan, source=SOURCE)
    # 没有剩余介质时，空槽仍应打开安全清理入口。
    assert summary['safeItems'] == 1, summary
    operation = host.value('cacheCleanSafe', scanId=scan, source=SOURCE)['operationId']
    completed(host, (operation, scan), (1, 1, 1, 0, 0))
    assert not (slots / '0').exists()
    assert linked.is_symlink() and linked.resolve() == outside and outside.is_dir()
    assert all(path.is_dir() for path in aliases)


def scenario(fixture):
    seed(fixture)
    job = prepared(fixture, POLICY)
    task = fixture.folder(job)
    slots = task / 'transfers'
    # 槽位必须来自实际分卷安装，不靠伪造下载记录创建。
    assert sorted(path.name for path in slots.iterdir()) == ['0', '1']
    outside = fixture.home / 'outside'
    outside.mkdir(mode=0o700)
    with fixture.host() as host:
        clean_mixed(host, slots)
        clean_directory_only(host, slots, outside)
    # 缓存目录清理不能解除父任务的绑定，也不能伤及正式游戏。
    installed(fixture, job, TREE)
    assert task.is_dir() and fixture.retired(job)


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-game-slots-') as temp:
        base = Path(temp)
        fixture = Fixture(Path(sys.argv[1]).resolve(), base / 'home', base / 'http')
        fixture.http.mkdir(mode=0o700)
        with serving(fixture.http):
            scenario(fixture)
