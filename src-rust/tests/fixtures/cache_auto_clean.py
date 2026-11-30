"""真实游戏终态触发后台缓存整理，开关两侧使用同一业务路径。"""

from pathlib import Path
from tempfile import TemporaryDirectory
from time import sleep
from unittest.mock import patch
import json
import sys

import game_install_seed as game
from cache_game_scan import PARTS, durable_plan
from cache_resource_scan import helper
from download_center_host import Fixture, serving, until
from game_install_cases import enqueue, installed


TRIGGER = 'cache-trigger-game'
TRIGGER_FOLDER = '缓存结算夹具'
GATED = '媒体/volume.dat'


def trigger_package(fixture):
    source = fixture.root / 'resource/Game' / game.FOLDER / game.release_path('cn', 'tree')
    published = json.loads(source.read_bytes())
    # 使用旧夹具的真实 HTTP 字节，只给新任务一个有正文屏障的目标，避免其他成员先结算。
    asset = next(item for item in published['assets'] if item['path'] == GATED)
    with patch.object(game, 'GAME', TRIGGER):
        target = game.release('tree', [{**asset, 'path': game.ENTRY}], dict(kind='files'))
        game.package(fixture.root / 'resource/Game' / TRIGGER_FOLDER, [target])
    # 新游戏交付单通过生产资源目录登记，两个任务的所有权和正式目录相互独立。
    listing = helper(fixture, 'resource-update', 'games')
    assert {game.GAME, TRIGGER} <= {entry['id'] for entry in listing}, listing


def finished(fixture, host, job):
    host.phase(job, 'complete')
    until(lambda: fixture.retired(job))


def prepared(fixture, policy):
    with fixture.host() as host:
        job = enqueue(host, 'split')
        finished(fixture, host, job)
        installed(fixture, job, game.TREE)
        result = host.value('cacheSavePolicy', policy=policy)
        # 保存发生在关闭旧宿主前，策略只可影响下一次正式宿主启动。
        assert result['saved'] == policy and not result['active']['enabled'], result
    return job


def contents(paths):
    return {path: path.read_bytes() for path in paths}


def trigger(fixture, host, prior):
    row = host.value('enqueueGame', gameId=TRIGGER, channel='cn', quality='tree')
    # 启动清理关闭，第二个任务的正文没有放行时也不能移除旧缓存。
    try:
        until((fixture.http / 'body.reached').exists)
        # 单次唤醒使用 400ms 安静窗口及 300ms 轮询。先跨过两段时间才放行正文。
        sleep(0.8)
        assert contents(prior) == prior
    finally:
        # 任何断言失败都要允许隔离下载正常退出，避免长时间持有宿主锁。
        (fixture.http / 'body.release').touch()
    finished(fixture, host, row['jobId'])
    return row['jobId']


def verify_idle(host, enabled):
    state = host.value('cacheAutoStatus')
    # 无实际后台盘点时不能用空快照冒充零占用，包括启用但关闭启动清理的宿主。
    assert state['enabled'] is enabled and state['phase'] == 'idle', state
    assert state['scanId'] is None and state['operationId'] is None, state


def check_clean_report(host, report, limit):
    # 只盘点的轮次不制造删除号，超限组可读到真实解绑结果和随后的重扫。
    if limit:
        assert report['cleanId'] is None, report
        return
    operation = report['cleanId']
    assert operation and operation == report['operationId'], report
    result = host.value('cacheCleanStatus', operationId=operation)
    page = host.value('cacheCleanPage', operationId=operation, offset=0)
    assert result['deleted'] > 0 and result['rescanId'] == report['scanId'], result
    assert any(row['outcome'] == 'deleted' and row['code'] == 'CACHE_DELETED' for row in page['items']), page


def automatic_snapshot(host, policy):
    report = until(lambda: host.value('cacheAutoStatus'), lambda state: state['phase'] in ('complete', 'failed'))
    assert report['phase'] == 'complete' and 'game_install' in report['triggers'], report
    assert report['scanId'], report
    check_clean_report(host, report, policy['limitGiB'])
    # complete 要随真实快照发布。直接读取小计即可，不用手动盘点刷新编号。
    summary = host.value('cacheSummary', scanId=report['scanId'])
    limit = summary['capacity']
    configured = policy['limitGiB'] << 30
    assert limit['limit'] == str(configured) and int(limit['protected']) > 0, summary
    assert limit['over'] == str(max(0, int(summary['allocated']) - configured)), summary
    return summary


def after_event(host, prior, policy):
    # 保持宿主运行，用后台回执与实际磁盘确认结果，不调用主动扫描或清理指令。
    if not policy['enabled']:
        # 超过连续事件合并上界与下一轮询时刻以后，才关闭负例宿主。
        sleep(2.5)
        verify_idle(host, False)
        assert contents(prior) == prior
        return
    summary = automatic_snapshot(host, policy)
    if policy['limitGiB'] == 0:
        assert all(not path.exists() for path in prior)
        assert 'Unknown' in summary['capacity']['reasons'], summary
    else:
        # 未超限时仍应发布真实盘点，旧分卷继续可清但没有发生删除。
        assert summary['capacity']['over'] == '0' and summary['safeItems'] >= len(prior), summary
        assert contents(prior) == prior


def scenario(fixture, policy):
    tree = game.seed(fixture, gate=True)
    trigger_package(fixture)
    past = prepared(fixture, policy)
    folder = fixture.folder(past)
    prior = contents(folder / '游戏资源/媒体' / name for name in PARTS)
    proof = durable_plan(fixture, past)
    # 用户的未知缓存文件没有归属证明，即使自动清理开启也不能处理。
    foreign = folder / 'keep.cache'
    foreign.write_bytes(b'unknown')
    blocks = [path.stat().st_blocks for path in prior]
    assert min(blocks) > 0, prior.keys()
    with fixture.host() as host:
        assert host.value('cachePolicy')['active'] == policy
        verify_idle(host, policy['enabled'])
        assert contents(prior) == prior
        current = trigger(fixture, host, prior)
        assert current != past
        after_event(host, prior, policy)
        # 旧任务正式内容及其账本未受后台影响，新任务也确已落到不同的正式目录。
        installed(fixture, past, game.TREE)
        entry = fixture.root / 'Game' / current / TRIGGER_FOLDER / game.ENTRY
        assert entry.read_bytes() == tree[GATED]
        assert durable_plan(fixture, past) == proof and foreign.read_bytes() == b'unknown'


def isolated(binary, policy):
    # 每次真实事件使用空白 HOME 与监听端口，缓存候选不会跨用例复用。
    with TemporaryDirectory(prefix='cache-auto-') as temp:
        base = Path(temp)
        with TemporaryDirectory(prefix='http-', dir=base) as http, serving(Path(http)):
            scenario(Fixture(binary, base / 'home', Path(http)), policy)


if __name__ == '__main__':
    executable = Path(sys.argv[1]).resolve()
    for enabled, limit in ((False, 0), (True, 0), (True, 1)):
        isolated(executable, dict(enabled=enabled, limitGiB=limit, retentionDays=0, onStartup=False))
