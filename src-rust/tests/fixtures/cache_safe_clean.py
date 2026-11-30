"""生产宿主按盘点身份删除原缓存，扫描后换入的同名字节保持原样。"""

from pathlib import Path
from tempfile import TemporaryDirectory
import sys

from cache_resource_scan import BOOTSTRAP, BOOTSTRAP_PROOF, INDEX, PACKAGE, interrupt_bootstrap
from cache_space_scan import start
from download_center_host import Fixture, until


def stage(fixture):
    cache = fixture.root / 'cache/resource'
    # 使用实际 ready 与解绑之间的边界，原始身份证据由资源服务写入。
    interrupt_bootstrap(fixture, cache / BOOTSTRAP[0])
    assert fixture.query('SELECT phase FROM resource_ledger WHERE id=1') == ('ready',)
    with fixture.host() as host:
        policy = host.value('cachePolicy')['saved']
        saved = host.value('cacheSavePolicy', policy={**policy, 'retentionDays': 0})
        assert saved['saved']['retentionDays'] == 0 and saved['active'] == policy, saved
    # 关闭上一个宿主，下一次启动才会使用零天策略；不用更改文件时间绕过业务规则。
    return cache


def page(host, scan_id):
    view = host.value('cachePage', scanId=scan_id, offset=0)
    # 此夹具的所有对象都在第一页，按叶名映射前先核对没有重复或遗漏。
    by_name = {row['name']: row for row in view['items']}
    assert view['next'] is None and len(by_name) == len(view['items']), view
    return by_name


def swap_candidate(fixture, path):
    expected = path.read_bytes()
    # 让原 inode 在枚举范围外保持存活。换入字节完全相同的文件，单靠摘要不足以认领。
    original = path.stat().st_ino
    adopted = path.rename(fixture.home / 'original-outside-cache.toml')
    assert path.write_bytes(expected) == len(expected)
    substitute = path.stat().st_ino
    assert adopted.stat().st_ino == original and substitute != original
    return expected, adopted, substitute


def clean(host, scan_id, replaced_id):
    operation = host.value('cacheCleanSafe', scanId=scan_id)['operationId']
    assert operation != scan_id
    finished = until(lambda: host.value('cacheCleanStatus', operationId=operation),
                     lambda status: status['phase'] != 'cleaning')
    assert (finished['operationId'], finished['phase']) == (operation, 'complete'), finished
    assert tuple(finished[key] for key in ('total', 'processed', 'deleted', 'skipped', 'failed')) == (2, 2, 1, 1, 0), finished
    # 日志只应引用本轮被替换的条目，原候选的成功不能掩盖那次跳过。
    assert finished['issueCount'] == 1 and finished['issues'][0].startswith(f'条目 {replaced_id}：'), finished
    assert isinstance(finished['rescanId'], str) and finished['rescanId'] not in (operation, scan_id), finished
    return finished['rescanId']


def verify(host, refreshed, retained):
    # 使用清理回执带来的重新盘点；再次主动发送 cacheScan 会掩盖自动刷新漏接。
    report = until(lambda: host.value('cacheStatus', operationId=refreshed),
                   lambda status: status['phase'] != 'scanning')
    assert report['operationId'] == refreshed and report['phase'] in ('complete', 'partial'), report
    summary = host.value('cacheSummary', scanId=refreshed)
    rows = page(host, refreshed)
    # 重扫单独重新识别替代物，它的同名不能继续授予释放资格。
    assert summary['safeItems'] == 0 and summary['estimated'] == '0', summary
    assert BOOTSTRAP[1] not in rows and retained.name in rows, rows
    row = rows[retained.name]
    assert row['state'] == 'Unknown' and not row['selectable'], row


def scenario(fixture):
    cache = stage(fixture)
    retained, removed = (cache / name for name in BOOTSTRAP)
    active = [fixture.root / path for path in (INDEX, PACKAGE)]
    proof = cache / BOOTSTRAP_PROOF
    before = [path.read_bytes() for path in [*active, proof]]
    with fixture.host() as host:
        scan_id, report = start(host)
        assert report['phase'] == 'complete', report
        rows = page(host, scan_id)
        # 检查两个真实文件都经过 Safe 判定，确保后续跳过来自执行期复核。
        safe = {key for key, row in rows.items() if row['state'] == 'Safe' and row['selectable']}
        assert safe == set(BOOTSTRAP), rows
        assert host.value('cacheSummary', scanId=scan_id)['safeItems'] == len(safe)
        expected, adopted, substitute = swap_candidate(fixture, retained)
        refreshed = clean(host, scan_id, rows[retained.name]['id'])
        # 直接核对磁盘上的叶、外部原件及发布凭据，再信任新的盘点摘要。
        assert not removed.exists() and not removed.is_symlink()
        assert retained.stat().st_ino == substitute and retained.read_bytes() == adopted.read_bytes() == expected
        assert [path.read_bytes() for path in [*active, proof]] == before
        verify(host, refreshed, retained)


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-safe-') as temp:
        home = Path(temp)
        (home / '.tmp').mkdir(mode=0o700)
        scenario(Fixture(Path(sys.argv[1]).resolve(), home, home / 'unused-http'))
