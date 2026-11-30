"""在成员暂停提交与父任务观察之间强杀宿主，验证实际 HTTP 请求、磁盘进度和续传授权。"""

import json

from download_center_cut import syscall_cut
from download_center_host import Host, ready_socket
from download_center_packages import helper
from game_install_seed import ENTRY, FOLDER, GAME, TREE, release, release_path, seed


def seed_window(fx):
    # 保证有已完成成员、未完成写者和超过窗口的未派发成员，不靠暂停时刻猜测进度。
    tree = {ENTRY: TREE[ENTRY], **{f'卷{i}.dat': bytes([i]) * 65536 for i in range(12)}}

    def publication(media):
        assets = [media.asset(item, 'hold' if index > 1 else None) for index, item in enumerate(tree.items())]
        return [release('network', assets, {'kind': 'files'})]

    seed(fx, wizard=publication)
    # 探测退避会交还文件槽。窗口至多八项，七个慢写者不能占掉故障源下一次重试的位置。
    helper(fx, ('download-config', 'set', '8', '8', '1', '0', '12'))
    target = fx.root / 'resource/Game' / FOLDER / release_path('cn', 'network')
    assets = json.loads(target.read_bytes())['assets']
    routes = [a['urls'][0].rsplit('/', 1)[1] for a in assets]
    scenario = fx.http / 'scenario.json'
    healthy = scenario.read_bytes()
    rules = json.loads(healthy)
    rules['/' + routes[1]] = [{'status': 503, 'repeat': True}]
    scenario.write_text(json.dumps(rules))
    return tree, routes, healthy


def member_paused(call):
    # transfer.json 已改名，但工人还没有退出最终的目录 fsync，父任务看不到内存暂停快照。
    directory = call.fd_path(0)
    if directory.parent.name != 'transfers' or directory.name != '1':
        return False
    record = directory / 'transfer.json'
    return record.is_file() and json.loads(record.read_bytes())['intent'] == 'network_pause'


def interrupt(fx):
    with syscall_cut('fsync', member_paused, fx.launch) as (child, hit):
        host = Host(child, ready_socket(child.stdout))
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='network')['jobId']
        hit()
        # 不伪造父日志：此刻下载意图仍是 Run，而且暂停的成员没有机会通知父任务。
        assert fx.game(job)['phase'] == 'downloading'
        host.crash()
    return job


def failed_parent_write(fx, host, job):
    # 只拒绝父任务写入继续意图；子下载仍能在自己的日志中确认暂停。
    fx.script(f"CREATE TRIGGER reject_resume BEFORE UPDATE ON game_tasks WHEN NEW.job_id={int(job)} "
              "AND json_extract(NEW.record,'$.phase')='queued' BEGIN SELECT RAISE(FAIL,'resume denied'); END")
    try:
        assert 'value' not in host.reply('resume', jobId=job)
    finally:
        fx.script('DROP TRIGGER reject_resume')


def member_rows(folder):
    return [json.loads(p.read_bytes()) for p in (folder / 'transfers').glob('*/transfer.json')]


def network_recovery(fx, installed):
    tree, routes, healthy = seed_window(fx)
    job = interrupt(fx)
    prior = [fx.requests(route) for route in routes]
    members = fx.folder(job) / 'transfers'
    registered = set(members.iterdir())
    assert 1 < len(registered) < len(tree) and len(prior[1]) > 1
    # 故障在恢复前已消失；即便所有来源都可用，也不能擅自补窗口或唤醒其余写者。
    (fx.http / 'scenario.json').write_bytes(healthy)
    (fx.http / 'hold.release').touch()
    with fx.host() as host:
        row = host.phase(job, 'paused')
        reason = row['error']
        assert 'HTTP 状态 503' in reason and f'重试 {len(prior[1]) - 1} 次' in reason
        assert row['bytesPerSecond'] == 0
        assert 0 < row['received'] < row['total'] and set(members.iterdir()) == registered
        failed_parent_write(fx, host, job)
        assert host.phase(job, 'paused')['error'] == reason
        # 确认已落盘却未能提交父队列时，普通暂停本身仍不能成为重启授权。
        assert {r['intent'] for r in member_rows(fx.folder(job)) if r['phase'] == 'paused'} == {'pause'}
        host.crash()
    with fx.host() as host:
        assert host.phase(job, 'paused') == row
        assert [fx.requests(route) for route in routes] == prior
        assert host.value('resume', jobId=job)['error'] is None
        host.phase(job, 'complete')
        installed(fx, job, tree)
        # 入口始终是同一已发布文件；故障成员必须从同一父号下获得新一轮尝试。
        assert fx.requests(routes[0]) == prior[0] and len(fx.requests(routes[1])) > len(prior[1])


def cancel_network_pause(fx):
    tree, routes, _ = seed_window(fx)
    with fx.host() as host:
        job = host.value('enqueueGame', gameId=GAME, channel='cn', quality='network')['jobId']
        row = host.phase(job, 'paused')
        assert 'HTTP 状态 503' in row['error'] and '重试 3 次' in row['error']
        assert 0 < row['received'] < row['total']
        members = member_rows(fx.folder(job))
        # 网络暂停回执到达时，生产调度器中的其它正文写者已排空，还有成员没有预留。
        assert len(members) < len(tree)
        assert {r['phase'] for r in members} == {'completed', 'paused'}
        traffic = [fx.requests(route) for route in routes]
        host.value('cancel', jobId=job)
        assert host.phase(job, 'cancelled')['error'] is None
        assert {r['phase'] for r in member_rows(fx.folder(job))} == {'completed', 'cancelled'}
        assert [fx.requests(route) for route in routes] == traffic
