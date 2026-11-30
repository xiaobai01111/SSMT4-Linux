"""用真实资源结算残留验证宿主的手动选择、确认、重试和执行期复核。"""

from pathlib import Path
from tempfile import TemporaryDirectory
import fcntl
import os
import sys
import time

from cache_resource_scan import BOOTSTRAP, BOOTSTRAP_PROOF, INDEX, PACKAGE, interrupt_bootstrap
from cache_safe_clean import page, swap_candidate
from cache_space_scan import allocated, files, start, total
from download_center_host import Fixture, until


UNKNOWN = 'manual-unclaimed.bin'
STEM = '2025-10-04-[2d669133-7795-4195-9472-d31cfc20f7db]'
PLAIN = STEM + '.log'
SAFE_LOGS = (PLAIN, STEM + '-0000000002.log')
ACTIVE = STEM + '-0000000001.log'
ARCHIVE = 'logs-[53fb3ebc-9748-4027-909c-da378bb42d8c].zip'
LOGS_KEEP = (ACTIVE, STEM + '.log.gz', 'unrelated.log', 'Game/1/container.log')


def stage(fixture):
    cache = fixture.root / 'cache/resource'
    # 在首次解绑前中断实际初始化。默认保留期把已结候选留给明确手动确认。
    first = cache / BOOTSTRAP[0]
    interrupt_bootstrap(fixture, first)
    assert fixture.query('SELECT phase FROM resource_ledger WHERE id=1') == ('ready',)
    (cache / UNKNOWN).write_bytes(b'unclaimed')
    return cache


def checked_preview(view, rows=()):
    # 预览按项目与实际选择的叶分别计数，保留期内的字节也单独显示。
    retained = [row for row in rows if row['state'] == 'Retained']
    expected = {
        'projects': len({row['groupId'] for row in rows}),
        'items': len(rows),
        'files': files(rows),
        'estimated': str(total(rows, 'estimated')),
        'retained': str(total(retained)),
        'retainedItems': len(retained),
    }
    assert {key: view[key] for key in expected} == expected, view
    assert isinstance(view['previewId'], str) and view['previewId'], view
    return view['previewId']


def preview(host, scan_id, mode):
    return host.value('cachePreview', scanId=scan_id, mode=mode)


def add(host, current, rows):
    # 只传本次新增的叶，服务端负责保留上一版本已经选中的内容。
    view = host.value('cachePreviewAdd', previewId=current, ids=[rows[-1]['id']])
    next_id = checked_preview(view, rows)
    # 任何修改都换确认编号。上一版本的确认内容不能应用在追加后的集合。
    assert next_id != current
    rejected(host, 'cacheCleanConfirm', previewId=current, confirmed=True)
    return next_id


def rejected(host, op, **fields):
    response = host.reply(op, **fields)
    assert 'error' in response and 'value' not in response, (op, fields, response)


def reject_inputs(host, empty, candidates):
    # 未确认、字段遗漏和任意文件路径都必须被拒绝，预览仍可继续使用。
    cache, rows = candidates
    path = cache / BOOTSTRAP[0]
    rejected(host, 'cacheCleanConfirm', previewId=empty)
    rejected(host, 'cacheCleanConfirm', previewId=empty, confirmed=False)
    rejected(host, 'cacheCleanConfirm', previewId=empty, confirmed=True, path=str(path))
    rejected(host, 'cachePreviewAdd', previewId=empty, ids=[str(path)])
    rejected(host, 'cachePreviewAdd', previewId=empty, ids=[rows[BOOTSTRAP[0]]['id']] * 97)
    other = rows[BOOTSTRAP[1]]['id']
    # 即使同批还有合法选项，混入一件受保护对象仍应整批拒绝。
    for name in [BOOTSTRAP_PROOF, UNKNOWN]:
        rejected(host, 'cachePreviewAdd', previewId=empty, ids=[other, rows[name]['id']])


def completed(host, execution, counts):
    operation, prior_scan = execution
    status = until(lambda: host.value('cacheCleanStatus', operationId=operation),
                   lambda item: item['phase'] != 'cleaning')
    assert (status['operationId'], status['phase']) == (operation, 'complete'), status
    assert tuple(status[key] for key in ('total', 'processed', 'deleted', 'skipped', 'failed')) == counts, status
    scan_id = status['rescanId']
    assert isinstance(scan_id, str) and scan_id not in (operation, prior_scan), status
    # 用回执的重扫号核对结果，不发起新扫描掩盖宿主遗漏。
    rescan = until(lambda: host.value('cacheStatus', operationId=scan_id), lambda item: item['phase'] != 'scanning')
    assert rescan['operationId'] == scan_id and rescan['phase'] in ('complete', 'partial'), rescan
    return scan_id, status


def confirm_and_rescan(host, selection, counts):
    # 重发相同确认即使遇上快速完成，也只能得到同一执行号。
    selected, prior_scan = selection
    confirmation = dict(previewId=selected, confirmed=True)
    operation = host.value('cacheCleanConfirm', **confirmation)['operationId']
    assert operation not in (selected, prior_scan)
    assert host.value('cacheCleanConfirm', **confirmation)['operationId'] == operation
    scan_id, status = completed(host, (operation, prior_scan), counts)
    assert host.value('cacheCleanConfirm', **confirmation)['operationId'] == operation
    return scan_id, status


def protected_rows(rows):
    # 回执仍有业务引用，无归属条目仍然独立计量。两种情况均禁止加入手动选择。
    assert rows[BOOTSTRAP_PROOF]['state'] == 'InUse' and not rows[BOOTSTRAP_PROOF]['selectable'], rows
    unknown = rows[UNKNOWN]
    assert (unknown['source'], unknown['state'], unknown['selectable']) == (None, 'Unknown', False), unknown


def choose_one(host, scan_id, cache):
    rows = page(host, scan_id)
    first, second = (rows[name] for name in BOOTSTRAP)
    assert {row['state'] for row in [first, second]} == {'Retained'}
    assert all(row['selectable'] and total([row]) == allocated(cache / row['name']) for row in [first, second])
    protected_rows(rows)
    all_unused = checked_preview(preview(host, scan_id, 'allUnused'), [first, second])
    rejected(host, 'cacheCleanConfirm', previewId=all_unused, confirmed=False)
    empty = checked_preview(preview(host, scan_id, 'selected'))
    reject_inputs(host, empty, (cache, rows))
    current = add(host, empty, [first])
    rejected(host, 'cachePreviewAdd', previewId=empty, ids=[second['id']])
    add(host, current, [first, second])
    # 新建已选预览从空开始。实际只确认第一件，使另一件还有独立的释放验证机会。
    single = checked_preview(preview(host, scan_id, 'selected'))
    return add(host, single, [first])


def changed_before_execution(fixture, host, scan_id):
    # 自动复扫留下第二件；全未使用模式也不能绕开执行时的原始 inode 绑定。
    path = fixture.root / 'cache/resource' / BOOTSTRAP[1]
    rows = page(host, scan_id)
    assert BOOTSTRAP[0] not in rows and rows[path.name]['state'] == 'Retained', rows
    selected = checked_preview(preview(host, scan_id, 'allUnused'), [rows[path.name]])
    expected, original, substitute = swap_candidate(fixture, path)
    refreshed, result = confirm_and_rescan(host, (selected, scan_id), (1, 1, 0, 1, 0))
    assert result['issueCount'] == 1, result
    assert path.stat().st_ino == substitute and path.read_bytes() == original.read_bytes() == expected
    # 旧预览被执行复核拒绝后，新的盘点也要如实计量但保护替代物。
    verify = page(host, refreshed)
    assert verify[path.name]['state'] == 'Unknown' and not verify[path.name]['selectable'], verify
    assert host.value('cacheSummary', scanId=refreshed)['estimated'] == '0'
    protected_rows(verify)


def seed_logs(logs):
    for name in (*SAFE_LOGS, ARCHIVE, *LOGS_KEEP):
        path = logs / name
        path.parent.mkdir(parents=True, exist_ok=True)
        # 日志生产协议只管理当前用户的私有文件，不能依赖测试进程的 umask。
        path.touch(mode=0o600)
        path.write_text(name, encoding='utf-8')
    # 安全清理只删除已过保留期的卷，ZIP 需要显式确认提前清理。
    old = time.time() - 90 * 86400
    for name in SAFE_LOGS:
        os.utime(logs / name, (old, old))


def category_rows(host, scan_id, source):
    result = host.value('cachePage', scanId=scan_id, offset=0, source=source)
    assert result['next'] is None and all(row['source'] == source for row in result['items']), result
    # 摘要和分类页来自同一次盘点，其他分类的占用不能混入右侧。
    summary = host.value('cacheSummary', scanId=scan_id, source=source)
    assert summary['displayRows'] == len(result['items']), summary
    assert summary['allocated'] == str(total(result['items'])), summary
    return {row['name']: row for row in result['items']}


def check_category_scope(host, scan_id):
    default = page(host, scan_id)
    logs = category_rows(host, scan_id, 'logs')
    assert set(logs) == {*SAFE_LOGS, ACTIVE, ARCHIVE} and not set(logs) & set(default), (logs, default)
    assert not any(row['orphaned'] for row in logs.values()), logs
    assert {name: row['state'] for name, row in logs.items()} == {
        **dict.fromkeys(SAFE_LOGS, 'Safe'), ACTIVE: 'InUse', ARCHIVE: 'Retained'}
    resource = category_rows(host, scan_id, 'resource_updater')
    assert resource[BOOTSTRAP[0]]['id'] == default[BOOTSTRAP[0]]['id']
    # 有效但不属于当前分类的编号必须让宿主拒绝整个选择批次。
    for scope in ({}, {'source': 'resource_updater'}):
        empty = checked_preview(host.value('cachePreview', scanId=scan_id, mode='selected', **scope))
        rejected(host, 'cachePreviewAdd', previewId=empty, ids=[logs[PLAIN]['id']])
    empty = checked_preview(host.value('cachePreview', scanId=scan_id, mode='selected', source='logs'))
    rejected(host, 'cachePreviewAdd', previewId=empty, ids=[default[BOOTSTRAP[0]]['id']])


def clean_logs(logs, host, scan_id):
    assert all((logs / name).is_file() for name in (*SAFE_LOGS, ARCHIVE, *LOGS_KEEP))
    operation = host.value('cacheCleanSafe', scanId=scan_id, source='logs')['operationId']
    # 不同分类的安全清理不能复用日志批次的执行号。
    rejected(host, 'cacheCleanSafe', scanId=scan_id)
    # 同一批两个独立卷都应删除，不能因本批自身的隔离租约而跳过。
    scan_id, _ = completed(host, (operation, scan_id), (2, 2, 2, 0, 0))
    assert not any((logs / name).exists() for name in SAFE_LOGS) and (logs / ARCHIVE).is_file()
    rows = category_rows(host, scan_id, 'logs')
    view = host.value('cachePreview', scanId=scan_id, mode='allUnused', source='logs')
    selection = checked_preview(view, [rows[ARCHIVE]])
    scan_id, _ = confirm_and_rescan(host, (selection, scan_id), (1, 1, 1, 0, 0))
    assert not (logs / ARCHIVE).exists()
    assert all((logs / name).read_text(encoding='utf-8') == name for name in LOGS_KEEP)
    assert set(category_rows(host, scan_id, 'logs')) == {ACTIVE}
    return scan_id

def scenario(fixture):
    cache = stage(fixture)
    candidates = [cache / name for name in BOOTSTRAP]
    protected = [fixture.root / INDEX, fixture.root / PACKAGE, cache / BOOTSTRAP_PROOF, cache / UNKNOWN]
    before = [path.read_bytes() for path in protected]
    logs = fixture.root / 'logs'
    seed_logs(logs)
    # 让独立文件句柄持锁，核对活跃卷不能依赖当前宿主的日志状态。
    with (logs / ACTIVE).open(mode='rb') as writer, fixture.host() as host:
        fcntl.flock(writer, fcntl.LOCK_EX)
        scan_id, status = start(host)
        assert status['phase'] == 'complete', status
        check_category_scope(host, scan_id)
        selected = choose_one(host, scan_id, cache)
        assert all(path.is_file() for path in candidates), '预览和拒绝请求期间修改了缓存'
        refreshed, result = confirm_and_rescan(host, (selected, scan_id), (1, 1, 1, 0, 0))
        assert result['issueCount'] == 0, result
        assert not candidates[0].exists() and candidates[1].is_file()
        rejected(host, 'cachePreview', scanId=scan_id, mode='allUnused')
        refreshed = clean_logs(logs, host, refreshed)
        assert candidates[1].is_file()
        changed_before_execution(fixture, host, refreshed)
    # 人工确认也只能解绑获准叶。正式索引、账本、回执和未知文件的字节都保留。
    assert [path.read_bytes() for path in protected] == before


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-manual-') as temp:
        home = Path(temp)
        (home / '.tmp').mkdir(mode=0o700)
        scenario(Fixture(Path(sys.argv[1]).resolve(), home, home / 'unused-http'))
