"""在真实文件解除链接前终止宿主，验证隔离恢复和重复清理。"""

from functools import partial
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import subprocess
import sys

from cache_resource_scan import BOOTSTRAP, BOOTSTRAP_PROOF, INDEX, PACKAGE
from cache_safe_clean import page, stage
from cache_space_scan import start
from download_center_cut import syscall_cut
from download_center_host import Fixture, Host, launch_child, ready_socket, until
from download_center_seed import environment


class LoggedFixture(Fixture):
    def launch(self, popen=subprocess.Popen):
        env = dict(environment(self.home), SSMT4_NATIVE_LOG_PIPE='1')
        # 原宿主和重开的宿主都写隔离文件，SIGKILL 不会因没人消费 stderr 管道而改变时序。
        with (self.home / 'cache-events.jsonl').open(mode='ab') as output:
            return launch_child(partial(popen, stderr=output), [self.binary, 'download-center-host'], env)

    def events(self, operation):
        # 同一日志中也有启动和其它业务事件，只核对本次操作的统一审计帧。
        rows = (json.loads(line) for line in (self.home / 'cache-events.jsonl').read_bytes().splitlines())
        return [row['event'] for row in rows if row.get('module') == 'cache_management' and row.get('operationId') == operation]


def hit_second_body(cache, paths):
    def boundary(call):
        body = call.path_at(0, 1)
        # 同名系统调用很多，只暂停属于实际缓存策略、位于受管父目录里的第二个隔离叶。
        if body.parent.parent != cache or body.name != 'body' or not body.parent.name.startswith('.ssmt4-cache-release-'):
            return False
        paths.append(body)
        return len(paths) == 2
    return boundary


def reported(host, operation, count):
    detail = host.value('cacheCleanPage', operationId=operation, offset=0)
    assert detail['operationId'] == operation and detail['next'] is None, detail
    assert len(detail['items']) == count, detail
    assert all(row['source'] == 'resource_updater' and row['outcome'] == 'deleted' for row in detail['items']), detail
    # 尚未执行的条目不得提前进入页，读到处理末尾时也没有下一页。
    tail = host.value('cacheCleanPage', operationId=operation, offset=count)
    assert tail == dict(operationId=operation, items=[], next=None), tail
    assert 'error' in host.reply('cacheCleanPage', operationId=operation, offset=count + 1)


def interrupt(fixture, cache):
    # 记录已发布候选的 inode，重启结果不能靠相同文件名或相同正文蒙混。
    originals = {path.stat().st_ino: path for path in (cache / name for name in BOOTSTRAP)}
    bodies = []
    with syscall_cut('unlinkat', hit_second_body(cache, bodies), fixture.launch) as (child, reached):
        host = Host(child, ready_socket(child.stdout))
        scan_id, status = start(host)
        assert status['phase'] == 'complete', status
        operation = host.value('cacheCleanSafe', scanId=scan_id)['operationId']
        reached()
        assert all(not path.exists() for path in originals.values())
        identity = bodies[-1].stat().st_ino
        original = originals[identity]
        progress = host.value('cacheCleanStatus', operationId=operation)
        # 第一个叶已提交结果，第二个叶只进隔离，真实进度只能是 1。
        assert (progress['phase'], progress['processed'], progress['deleted']) == ('cleaning', 1, 1), progress
        reported(host, operation, 1)
        host.crash()
    return operation, original, bodies[-1]


def pending_record(fixture):
    # 第一个已解绑项目已收尾，只剩尚在隔离区的持久记录。
    journal, = (fixture.root / 'config/cache-release').glob('*.json')
    saved = json.loads(journal.read_bytes())
    assert saved['state']['phase'] == 'isolated', saved
    return journal


def clear(host, scan_id, count):
    operation = host.value('cacheCleanSafe', scanId=scan_id)['operationId']
    result = until(lambda: host.value('cacheCleanStatus', operationId=operation), lambda row: row['phase'] != 'cleaning')
    assert (result['phase'], result['processed'], result['deleted']) == ('complete', count, count), result
    reported(host, operation, count)
    assert result['rescanId'], result
    # 重复提交同一请求只恢复原回执，既不改执行号也不再访问磁盘候选。
    assert host.value('cacheCleanSafe', scanId=scan_id)['operationId'] == operation
    return operation, result['rescanId']


def blocked(host, original, isolated):
    scan_id, report = start(host)
    assert report['phase'] == 'partial' and report['issueCount'], report
    row = page(host, scan_id)[original.name]
    # 同名替代物和隔离原件都还在，原有的释放资格不能授予新 inode。
    assert not row['selectable'], row
    assert original.read_bytes() == isolated.read_bytes()


def check_events(fixture, interrupted, completed):
    restored, finished, empty = completed
    first = fixture.events(interrupted)
    # 强制退出无法写终态，已删条目也只出现在 IPC 明细中。
    assert first == ['clean_started'], first
    recovery = fixture.events(restored)
    assert recovery == ['scan_started', 'clean_recovery', 'scan_finished'], recovery
    assert fixture.events(finished) == ['clean_started', 'clean_finished']
    assert fixture.events(empty) == ['clean_started', 'clean_finished']


def scenario(fixture):
    cache = stage(fixture)
    protected = {p: p.read_bytes() for p in (fixture.root / name for name in (INDEX, PACKAGE))}
    operation, original, isolated = interrupt(fixture, cache)
    journal = pending_record(fixture)
    inode, body = isolated.stat().st_ino, isolated.read_bytes()
    assert original.write_bytes(body) == len(body)
    substitute = original.stat().st_ino
    # 等字节也不能覆盖另一份对象；用应用本身的扫描触发无覆盖恢复。
    assert inode != substitute
    with fixture.host() as host:
        # 重启不认领内存里的旧执行号，持久恢复只对真实在盘记录生效。
        assert 'error' in host.reply('cacheCleanStatus', operationId=operation)
        assert 'error' in host.reply('cacheCleanPage', operationId=operation, offset=0)
        blocked(host, original, isolated)
        moved = original.rename(fixture.home / 'substitute')
        assert journal.exists() and moved.stat().st_ino == substitute
        scan_id, report = start(host)
        assert report['phase'] == 'complete', report
        row = page(host, scan_id)[original.name]
        assert row['selectable'] and row['state'] == 'Safe', row
        # 恢复同一个 inode 后重新核对成功，原件仍可安全清理，已删除的一件不会复生。
        assert original.stat().st_ino == inode and original.read_bytes() == body
        assert not isolated.exists() and not journal.exists()
        assert sum((cache / name).exists() for name in BOOTSTRAP) == 1
        finished, refreshed = clear(host, scan_id, 1)
        until(lambda: host.value('cacheStatus', operationId=refreshed), lambda state: state['phase'] == 'complete')
        empty, _ = clear(host, refreshed, 0)
    assert not any((cache / name).exists() for name in BOOTSTRAP)
    # 活动资源和归属回执仍留在已发布位置，替代物也没有被后续批次采用。
    assert moved.read_bytes() == body and (cache / BOOTSTRAP_PROOF).is_file()
    assert {path: path.read_bytes() for path in protected} == protected
    check_events(fixture, operation, (scan_id, finished, empty))


if __name__ == '__main__':
    with TemporaryDirectory(prefix='cache-restart-') as temp:
        home = Path(temp)
        (home / '.tmp').mkdir(mode=0o700)
        scenario(LoggedFixture(Path(sys.argv[1]).resolve(), home, home / 'unused-http'))
