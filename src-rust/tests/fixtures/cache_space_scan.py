"""以临时 HOME 的实际分配块、硬链接和权限验证宿主盘点快照。"""

from pathlib import Path
from tempfile import TemporaryDirectory
import os
import sys

from cache_resource_scan import BOOTSTRAP, interrupt_bootstrap
from download_center_host import Fixture, until


SOURCES = {'download', 'game_install', 'proton', 'resource_updater', 'logs'}
BUCKETS = dict(safe='Safe', retained='Retained', inUse='InUse',
               recoveryRequired='RecoveryRequired', unknown='Unknown')
SHARED = {'shared-a.bin', 'shared-b.bin'}
OUTSIDE = {'outside-shared.bin', 'outside-bootstrap.toml'}


def seed(fixture):
    cache = fixture.root / 'cache'
    candidate = cache / 'resource' / BOOTSTRAP[0]
    # 沿用真实初始化发布边界，取得可释放的正基线，而不是手写所有权记录。
    interrupt_bootstrap(fixture, candidate)
    for index in range(60):
        (cache / f'unknown-{index:02}.bin').write_bytes(b'unclaimed')
    # 同名未知项分别夹在两段原始路径中，占用不同但应在分页前合并。
    (cache / 'duplicate.bin').write_bytes(b'root body')
    (cache / 'resource/duplicate.bin').touch()

    sparse = cache / 'sparse.bin'
    tail = b'one allocated tail'
    with sparse.open(mode='xb') as output:
        output.seek(32 * 1024 * 1024)
        written = output.write(tail)
        assert written == len(tail)

    # 同物理对象有两个已枚举名字，第三个名字在缓存范围之外。
    linked = cache / 'shared-a.bin'
    linked.write_bytes(b'shared content')
    os.link(linked, cache / 'shared-b.bin')
    os.link(linked, fixture.home / 'outside-shared.bin')


def allocated(path):
    # Linux 以固定 512 字节单位报告 st_blocks，与文件系统块大小无关。
    return path.stat().st_blocks * 512


def start(host):
    scan_id = host.value('cacheScan')['operationId']
    # 同一编号贯穿等待和读页，防止误把另一轮完成状态当作本次结果。
    status = until(lambda: host.value('cacheStatus', operationId=scan_id),
                   lambda current: current['phase'] != 'scanning')
    return scan_id, status


def read_view(host, scan_id):
    summary = host.value('cacheSummary', scanId=scan_id)
    # 夹具放入的叶在 50 到 100 之间，两页刚好覆盖全部占用。
    first = host.value('cachePage', scanId=scan_id, offset=0)
    assert first['next'] == len(first['items']) == 50, first
    second = host.value('cachePage', scanId=scan_id, offset=first['next'])
    assert second['items'] and second['next'] is None, second
    return summary, [first, second]


def total(rows, key='allocated'):
    return sum(int(row[key]) for row in rows)


def files(rows):
    # 未展开目录自身的分配块参与容量，文件数量按合并行的原始叶数计算。
    return sum(row['count'] for row in rows if not row['directory'])


def verify_groups(rows):
    # 每个展示行携带整个组的去重统计，跨页时仍需一致。
    groups = {}
    for row in rows:
        assert isinstance(row['groupId'], str) and type(row['directory']) is bool, row
        groups.setdefault(row['groupId'], []).append(row)
    for group in groups.values():
        assert {item['groupFiles'] for item in group} == {files(group)}, group
        assert {item['groupAllocated'] for item in group} == {str(total(group))}, group


def verify_summary(summary, rows):
    assert all(type(summary[key]) is int for key in ('files', 'items', 'displayRows')), summary
    assert summary['displayRows'] == len(rows), summary
    assert (summary['files'], summary['items']) == (files(rows), sum(row['count'] for row in rows)), summary
    # 直接和各页的十进制整数核对，检测重复计量和分别计算产生的差异。
    for key in ('allocated', 'estimated'):
        assert summary[key] == str(total(rows, key)), summary
    for key, state in BUCKETS.items():
        assert summary[key] == str(total(row for row in rows if row['state'] == state)), summary
    assert summary['shared'] == str(total(row for row in rows if row['shared'])), summary
    assert sorted(item['source'] for item in summary['sources']) == sorted(SOURCES), summary
    for bucket in summary['sources']:
        # 夹具没有日志；各分类小计应等于默认页中对应来源的已认领叶。
        owned = [row for row in rows if row['source'] == bucket['source']]
        assert type(bucket['files']) is int and bucket['files'] == files(owned), bucket
        assert bucket['allocated'] == str(total(owned)), bucket


def checked_rows(view):
    summary, pages = view
    rows = [item for page in pages for item in page['items']]
    assert len({row['id'] for row in rows}) == len(rows), rows
    assert OUTSIDE.isdisjoint(row['name'] for row in rows), rows
    for row in rows:
        # IPC 字节字段用非负规范十进制文本，包括占用和估算为零的对象。
        for key in ('allocated', 'estimated', 'groupAllocated'):
            assert row[key] == str(int(row[key])) and int(row[key]) >= 0, row
        assert type(row['shared']) is bool, row
        assert type(row['count']) is int and row['count'] >= 1, row
    verify_summary(summary, rows)
    verify_groups(rows)
    return rows


def check_objects(cache, view):
    rows = checked_rows(view)
    sparse, = [row for row in rows if row['name'] == 'sparse.bin']
    actual = cache / 'sparse.bin'
    # 逻辑大小约 32 MiB，真实分配仅为文件末尾少量块。
    extent = actual.stat()
    occupied = extent.st_blocks * 512
    assert 0 < occupied < extent.st_size
    assert sparse['allocated'] == str(occupied), sparse
    shared, = [row for row in rows if row['name'] in SHARED]
    assert shared['allocated'] == str(allocated(cache / 'shared-a.bin')), shared
    assert shared['shared'] and shared['estimated'] == '0', shared
    unattributed = [row for row in rows if row['name'].startswith('unknown-')]
    assert len(unattributed) == 60, rows
    assert all(row['source'] is None and row['state'] == 'Unknown' and not row['selectable']
               for row in [*unattributed, sparse, shared]), rows
    merged, = [row for row in rows if row['name'] == 'duplicate.bin']
    assert (merged['count'], merged['state'], merged['estimated']) == (2, 'Unknown', '0'), merged
    actual = sum(allocated(cache / path) for path in ('duplicate.bin', 'resource/duplicate.bin'))
    assert merged['allocated'] == str(actual), merged
    # 两个可释放初始化候选提供正数，不能用全部预估为零蒙混通过。
    estimate = sum(allocated(cache / 'resource' / name) for name in BOOTSTRAP)
    assert estimate > 0 and view[0]['estimated'] == str(estimate), view[0]


def check_partial(fixture, host, previous_id):
    cache = fixture.root / 'cache'
    denied = fixture.folder('9')
    denied.mkdir(mode=0o700)
    (denied / 'denied-leaf.bin').write_bytes(b'private')
    # 普通用户用无读权限的目录。root 用对其他用户开放写入的无效归属目录。
    denied.chmod(0 if os.geteuid() else 0o777)
    try:
        scan_id, status = start(host)
        assert scan_id != previous_id, status
        assert status['phase'] == 'partial', status
        assert any('Permission denied' in issue or '权限' in issue for issue in status['issues']), status
        view = read_view(host, scan_id)
        rows = checked_rows(view)
    finally:
        denied.chmod(0o700)

    names = {item['name'] for item in rows}
    assert 'new-after-scan.bin' in names, names
    assert 'unknown-00.bin' not in names, names
    assert 'denied-leaf.bin' not in names, names
    assert int(view[0]['allocated']) > 0, view[0]
    linked, = [item for item in rows if item['name'] == BOOTSTRAP[0]]
    # 真实候选新增外部链接后仍计物理占用，清理估算与资格同时撤回。
    assert (linked['shared'], linked['estimated'], linked['selectable']) == (True, '0', False), linked
    assert linked['allocated'] == str(allocated(cache / 'resource' / BOOTSTRAP[0])), linked
    # 新一轮不能借前一轮的编号读取小计或续页。
    assert 'error' in host.reply('cacheSummary', scanId=previous_id)
    assert 'error' in host.reply('cachePage', scanId=previous_id, offset=50)


def check_inventory(fixture):
    seed(fixture)
    cache = fixture.root / 'cache'
    with fixture.host() as host:
        scan_id, status = start(host)
        assert status['phase'] == 'complete' and not status['issues'], status
        view = read_view(host, scan_id)
        check_objects(cache, view)
        end = view[0]['displayRows']
        assert host.value('cachePage', scanId=scan_id, offset=end) == {'items': [], 'next': None}
        assert 'error' in host.reply('cachePage', scanId=scan_id, offset=end + 1)

        # 改动已枚举文件，以及本来可释放的候选。当前页和小计必须仍按原快照返回。
        (cache / 'unknown-00.bin').unlink()
        (cache / 'new-after-scan.bin').write_bytes(b'new')
        os.link(cache / 'resource' / BOOTSTRAP[0], fixture.home / 'outside-bootstrap.toml')
        assert read_view(host, scan_id) == view
        check_partial(fixture, host, scan_id)


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-space-') as temp:
        home = Path(temp)
        (home / '.tmp').mkdir(mode=0o700)
        # 所有链接和模拟的权限错误均在本夹具结束时一并收回。
        fixture = Fixture(Path(sys.argv[1]).resolve(), home, home / 'unused-http')
        check_inventory(fixture)
