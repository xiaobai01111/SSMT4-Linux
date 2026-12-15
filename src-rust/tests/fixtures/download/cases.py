"""通过真实宿主验证队列、控制与安装；不把 SQLite 中写入的合成行当成测试结果。"""

from support.diagnostics import diagnostic_host, verify_network_log
from pathlib import Path
from tempfile import TemporaryDirectory
import json
import sys

from support.host import Fixture, serving, until
from download.assets import LABEL, default_asset
from download.migoto_recovery import migoto_renumbered
from download.ownership import ownership
from download.packages import package_cases, target, unregistered
from download.recovery import crash_points
from download.routes import missing_routes
from download.seed import BLOCK, FIRST, SECOND, seed


def not_installed(fx, release):
    # 只查列表会漏掉发布失败留下的未登记目录；磁盘和登记必须同时为空。
    asset = default_asset(release)
    assert not target(fx, asset).exists()
    unregistered(fx, asset)


def parallel_jobs(fx, host):
    # 去重只适用于未结束的同一组件版本，重复下单不应改变顺位。
    first = fx.partial(host, 'proton.first')
    assert host.enqueue('proton.first') == first
    queued = host.enqueue('proton.queued')
    assert queued != first
    # 同类 B 不能发正文，而不同类的 ZIP 和 tar 都能在 A 占槽时完成。
    for release in ('dxvk.ready', 'vkd3d.ready'):
        with fx.before_extract(host, release) as job:
            # 不在任务结束后才看空目录：三个类别各自持锁传输或解包时也不能创建旧根。
            assert LABEL.keys().isdisjoint(child.name for child in fx.root.iterdir())
            assert Path(fx.unpacked()[-1]).parent == fx.folder(job) / LABEL[release.split('.')[0]]
            assert (fx.folder(job) / 'archive').is_file() and not (fx.root / 'work').exists()
        host.phase(job, 'complete')
        fx.installed(release, job)
    # B 仍在队尾时即使已取得 jobId，也不能预取归档或推进传输快照。
    assert host.phase(queued, 'queued')['received'] == 0
    assert not fx.requests('proton.queued')
    host.value('pause', jobId=first)
    paused = host.phase(first, 'paused')
    assert paused['stageHistory'][-1]['received'] == paused['received'] >= BLOCK
    assert fx.partial(host, 'proton.queued') == queued
    return first, queued, paused['received']


def transfers(fx):
    with fx.host() as host:
        first, queued, saved = parallel_jobs(fx, host)
        host.crash()
    before = fx.requests('proton.first')
    # 请求日志从真实服务读取，区分只恢复缺失块与从头另开下载。
    assert before.count(FIRST) == 1 and SECOND in before, before
    with fx.host() as host:
        # 重启时 B 接回原槽；A 的继续只恢复排队，保持已确认分块和原顺位。
        assert host.phase(first, 'paused')['received'] == saved
        fx.partial(host, 'proton.queued')
        assert fx.requests('proton.first') == before
        host.value('resume', jobId=first)
        host.phase(first, 'queued')
        (fx.http / 'proton.first.release').touch()
        assert fx.requests('proton.first') == before
        (fx.http / 'proton.queued.release').touch()
        host.phase(queued, 'complete')
        host.phase(first, 'complete')
        after = fx.requests('proton.first')[len(before):]
        assert FIRST not in after and SECOND in after, after
        fx.installed('proton.queued', queued)
        fx.installed('proton.first', first)


def network_pause(fx):
    release = 'proton.first'
    path = fx.http / 'scenario.json'
    rules = json.loads(path.read_bytes())
    base = rules['/' + release][-1]
    # 第一块正常提交，第二块每次都在已承诺的 Content-Length 之前断开。
    rules['/' + release] = [dict(base, match={'Range': SECOND}, short=0), base]
    path.write_text(json.dumps(rules))
    with diagnostic_host(fx) as host:
        job = host.enqueue(release)
        paused = host.phase(job, 'paused')
        reason = paused['error']
        assert '正文' in reason and '重试 3 次' in reason and release not in reason, paused
        assert paused['received'] >= BLOCK, paused
        assert not host.value('list', scope='history')['items']
        host.crash()
    verify_network_log(fx, job, reason)
    before = fx.requests(release)
    # 来源已恢复，重启及另一同类任务完成都不能擅自唤醒此任务。
    rules['/' + release] = [base]
    path.write_text(json.dumps(rules))
    with fx.host() as host:
        host.phase(host.enqueue('proton.ready'), 'complete')
        assert host.phase(job, 'paused')['error'] == paused['error']
        assert fx.requests(release) == before
        host.value('resume', jobId=job)
        host.phase(job, 'complete')
        fx.installed(release, job)
    after = fx.requests(release)[len(before):]
    assert SECOND in after and FIRST not in after, after


def cancel_partial(fx, host, release):
    job = fx.partial(host, release)
    if release == 'proton.paused':
        host.value('pause', jobId=job)
        host.phase(job, 'paused')
    host.value('cancel', jobId=job)
    host.phase(job, 'cancelled')
    # 取消只有在写入者停止后才能入历史；即便原任务暂停，也要清掉暂存 data 和检查点。
    until(lambda: not fx.folder(job).exists())
    sql = 'SELECT phase,error FROM install_history WHERE job_id=? AND release_id=?'
    assert fx.query(sql, (job, release)) == ('cancelled', None)
    assert host.reply('resume', jobId=job).get('error')
    return job


def page_ids(host, scope):
    first = host.value('list', scope=scope)
    # 两页之间严格使用宿主给的末行游标，不用数组偏移模拟分页。
    ids = [row['jobId'] for row in first['items']]
    assert len(ids) == 50 and first['nextCursor'] == ids[-1]
    second = host.value('list', scope=scope, cursor=first['nextCursor'])
    assert second['nextCursor'] is None
    return ids + [row['jobId'] for row in second['items']]


def cancelled_queue(fx, host):
    # 先占一个真实槽，再创建超过一页的真实排队任务，不直接伪造账本历史。
    blocker = fx.partial(host, 'proton.cancel')
    waiting = [host.enqueue(f'proton.wait-{i}') for i in range(51)]
    assert page_ids(host, 'active') == [blocker, *waiting]
    for job in waiting:
        assert host.value('cancel', jobId=job)['phase'] == 'cancelled'
    assert all(not fx.requests(f'proton.wait-{i}') for i in range(51))
    return waiting


def clear_history(fx):
    with fx.host() as host:
        # 一个较早编号保持暂停；它在清空后完成时必须作为新历史出现。
        cancelled = cancelled_queue(fx, host)
        blocker = host.enqueue('proton.cancel')
        host.value('pause', jobId=blocker)
        host.phase(blocker, 'paused')
        installed = host.enqueue('dxvk.ready')
        host.phase(installed, 'complete')
        failed = host.enqueue('vkd3d.wrong-digest')
        host.phase(failed, 'failed')
        page = host.value('list', scope='history')
        assert (len(page['items']), page['nextCursor']) == (50, page['items'][-1]['jobId'])
        assert 'error' in host.reply('clearHistory', scope='active')
        assert host.value('clearHistory') is None
        assert not host.value('list', scope='history', cursor=page['nextCursor'])['items']
    with fx.host() as host:
        head = host.value('list', scope='history')
        assert (head['items'], head['nextCursor']) == ([], None)
        assert head['historyRevision'] != page['historyRevision']
        for job in (cancelled[0], installed, failed):
            assert host.value('get', jobId=job)['historyCleared']
        fx.installed('dxvk.ready', installed)
        assert host.phase(blocker, 'paused')['received'] >= BLOCK
        (fx.http / 'proton.cancel.release').touch()
        host.value('resume', jobId=blocker)
        host.phase(blocker, 'complete')
        assert [r['jobId'] for r in host.value('list', scope='history')['items']] == [blocker]


def cancellations(fx):
    with fx.host() as host:
        # 三种取消各有独立记录，任何一条都不得被解释成解包失败。
        cancelled = cancelled_queue(fx, host)
        active = cancel_partial(fx, host, 'proton.cancel')
        paused = cancel_partial(fx, host, 'proton.paused')
        cancelled += [active, paused]
        assert not fx.unpacked()
        for release in ('proton.cancel', 'proton.paused'):
            not_installed(fx, release)
        # 已取消的同一版本可重新下单；新 ID 的历史不覆盖旧结果。
        (fx.http / 'proton.cancel.release').touch()
        complete = host.enqueue('proton.cancel')
        assert complete != active
        host.phase(complete, 'complete')
        failed = host.enqueue('proton.bad')
        host.phase(failed, 'failed')
    stopped = fx.requests('proton.paused')
    # 用新进程核对从未在其内存出现的取消、安装成功和失败三类回执。
    with fx.host() as host:
        assert host.value('list', scope='active') == dict(items=[], nextCursor=None)
        ids = sorted([*cancelled, complete, failed], key=int, reverse=True)
        assert page_ids(host, 'history') == ids
        assert all(host.phase(job, 'cancelled')['error'] is None for job in cancelled)
        host.phase(failed, 'failed')
        host.phase(complete, 'complete')
    assert fx.requests('proton.paused') == stopped
    assert 'proton.paused' not in fx.local('proton')


def locked_install(fx, host):
    before = fx.home / 'hold-start'
    after = fx.home / 'hold-extract'
    # 两个独立屏障分别控制第一条 x 记录与真实解包器的最终退出。
    before.touch()
    after.touch()
    job = host.enqueue('proton.ready')
    # 先等工作树已经交给包装器，再检查安装锁和初始条目计数。
    until(fx.unpacked)
    locked = host.phase(job, 'extracting')
    assert locked['received'] == locked['total'] and locked['processedEntries'] == 0
    for op in ('pause', 'resume', 'cancel'):
        assert host.reply(op, jobId=job)['error'] == '安装已开始，不能更改此任务。'
    # 所有查询连接均已关闭。真实解包完成若干条目，但未结束本阶段时不能显示成功。
    before.unlink()
    snapshot = until(lambda: host.value('get', jobId=job), lambda r: r['processedEntries'] == 3)
    assert snapshot['phase'] == 'extracting'
    assert not target(fx, default_asset('proton.ready')).exists()
    assert 'proton.ready' not in fx.local('proton')
    after.unlink()
    done = host.phase(job, 'complete')
    assert done['processedEntries'] is None and done['diskWriteBytesPerSecond'] is None
    samples = [s['progress'] for s in done['stageHistory'] if s['stage'] == 'extracting']
    assert samples[-1]['entries'] == 3 and samples[-1]['writtenBytes'] is not None, samples
    fx.installed('proton.ready', job)


def failures(fx, host):
    # 在实际解包前核实完整进度；同一宿主的失败回执仍可带回本次传输的计量。
    with fx.before_extract(host, 'proton.bad') as job:
        active = host.phase(job, 'extracting')
        assert active['received'] == active['total'] == 65537, active
    failed = host.phase(job, 'failed')
    assert failed['received'] == failed['total'] == 65537, failed
    assert '解压' in failed['error']
    not_installed(fx, 'proton.bad')
    calls = fx.unpacked()
    for release in ('dxvk.wrong-digest', 'proton.wrong-digest'):
        # 摘要错误不得进入解包；不能单靠通过 ZIP 的成功用例证明 SHA-512 被核对。
        row = host.phase(host.enqueue(release), 'failed')
        assert row['error'] and '/' + release not in row['error'], row
        not_installed(fx, release)
    assert fx.unpacked() == calls
    existing = target(fx, default_asset('proton.ready'))
    # 同名已安装版本具有旧任务的收据，不应被新请求重新签发或覆盖。
    original = (existing / '.ssmt4-proton.toml').read_bytes()
    failed = host.phase(host.enqueue('proton.ready'), 'failed')
    assert '同名' in failed['error']
    assert (existing / '.ssmt4-proton.toml').read_bytes() == original


def installation(fx):
    with fx.host() as host:
        locked_install(fx, host)
        failures(fx, host)
        # 未经允许的字段、非规范 ID、超长帧与缺少换行都不改变任务。
        for job in ('0', '01', '9223372036854775808', 4):
            assert 'error' in host.reply('get', jobId=job)
        assert 'error' in host.reply('list', scope='history', path='/tmp')
        assert 'error' in host.reply('enqueue', kind='unknown', releaseId='proton.ready')
        assert 'error' in host.frame(b'{}')
        assert 'error' in host.frame(b' ' * 4095 + b'{}\n')


def seed_migoto_cache(fx):
    sources = fx.root / 'resource/3DMigoto'
    sources.mkdir(parents=True, exist_ok=True)
    sources.joinpath('sources.toml').write_text('''version = 2
[[sources]]
id = "xxmi-libs"
name = "XXMI"
repo = "Example/Library"
provider = "github_releases"
[sources.assets]
x86_64 = ["XXMI-{tag}.zip"]

[[sources]]
id = "projectbunny"
name = "ProjectBunny"
repo = "StarBobis/ProjectBunny"
provider = "github_releases"
[sources.assets]
x86_64 = ["ProjectBunny-PACKAGE-{tag}.zip"]
[sources.pinned]
version = "v7.4.2"
size = 42
sha256 = "0101010101010101010101010101010101010101010101010101010101010101"
published_at = "2025-06-18T08:06:04Z"
''')
    # 材料来自接入前的离线布局；宿主不能为已发布包再次联网或换发任务号。
    package = fx.root / '3DMigoto/packages/xxmi-libs/v1'
    files = package / 'files'
    files.mkdir(parents=True)
    files.joinpath('Manifest.json').write_text('{}')
    package.joinpath('receipt.json').write_text(json.dumps(
        dict(source='xxmi-libs', version=dict(version='v1', size=40, publishedAt='2026-01-01'))))


def migoto_cached(fx):
    seed_migoto_cache(fx)
    with fx.host() as host:
        # 即使已有缓存，不合规的标签也不能绕过宿主的 ID 校验。
        for version in ('../v1', 'v1/extra'):
            assert 'error' in host.reply('enqueueMigoto', source='xxmi-libs', version=version)
        # 语法合法的旧标签也不能从 Socket 绕过当前固定发行版本。
        assert 'error' in host.reply('enqueueMigoto', source='projectbunny', version='v7.4.1')
        row = host.value('enqueueMigoto', source='xxmi-libs', version='v1')
        job = row['jobId']
        assert (row['kind'], row['releaseId'], row['phase']) == ('migoto', 'xxmi-libs:v1', 'complete')
        assert host.value('get', jobId=job)['phase'] == 'complete'
        assert [item['jobId'] for item in host.value('list', scope='history')['items']] == [job]
        host.value('clearHistory')
    # 隐藏回执后重启：重复请求返回旧任务，但不能让它重新出现在历史页。
    with fx.host() as host:
        row = host.value('enqueueMigoto', source='xxmi-libs', version='v1')
        assert row['jobId'] == job and row['historyCleared']
        assert not host.value('list', scope='history')['items']


def enqueue_remote_mod(fx):
    sources = fx.root / 'resource/Mods'
    sources.mkdir(parents=True, exist_ok=True)
    # 从实际生产清单改造一个通用来源，避免重复实现端点声明。
    shipped = Path(__file__).resolve().parents[4] / 'resource/Mods/sources.toml'
    manifest = shipped.read_text().replace('id = "nexus"', 'id = "fixture-mirror"')
    manifest = manifest.replace('providers.nexus', 'providers.fixture-mirror').replace('grant_scheme = "nxm"', 'grant_scheme = "permit"')
    sources.joinpath('sources.toml').write_text(manifest + '''
[games.fixture-remote]
providers.fixture-mirror = "fixture"
providers.gamebanana = 42
''')
    grant = 'permit://fixture/mods/40/files/21?key=fixture-secret&expires=4102444800'
    request = dict(game='fixture-remote', task='60', workspace='dx12', provider='fixture-mirror', item=40, file=21,
                   name='实际 Mod 名称', grant=grant)
    with fx.host() as host:
        # 新来源继续使用通用账本，许可必须与活动声明和具体附件一致。
        for invalid in (dict(task=60), dict(name=' '), dict(provider='undeclared'), dict(provider='gamebanana'),
                        dict(grant=grant.replace('permit:', 'nxm:', 1)), dict(file=22), dict(game='not-registered')):
            error = host.reply('enqueueRemoteMod', **(request | invalid))
            assert 'error' in error and 'fixture-secret' not in json.dumps(error)
        row = host.value('enqueueRemoteMod', **request)
        job = row['jobId']
        # 不配置合成站点的凭据，正式工人应领单并留下可读历史，且不会联网。
        failed = host.phase(job, 'failed')
        assert (failed['kind'], failed['releaseId'], failed['name']) == (
            'remoteMod', 'fixture-remote:60:dx12:fixture-mirror:40:21', request['name'])
        # 终态从历史复合键重建附件，来源标识必须原样保留。
        assert failed['remoteMod']['provider'] == 'fixture-mirror'
        assert 'fixture-secret' not in json.dumps(failed)
    return job


def seed_mod_publication(fx):
    # 构造两个崩溃切点，只注入待验证的活动记录；重开宿主负责产生终态。
    fx.script("""INSERT INTO game_installations
        (game_id,job_id,folder,channel,quality,version,entry,plan_sha256) VALUES
        ('fixture-remote',60,'Fixture','cn','full','1','game.exe',lower(hex(zeroblob(32)))),
        ('fixture-collision',64,'Mod','cn','full','1','game.exe',lower(hex(zeroblob(32))));
        INSERT INTO remote_mod_jobs VALUES
        (61,'fixture-remote',60,'dx12','nexus',40,21,'本次发布','publishing'),
        (62,'fixture-remote',60,'dx12','nexus',41,21,'存在旧副本','publishing'),
        (63,'fixture-collision',64,'dx11','nexus',42,21,'游戏正文中的同名收据','publishing');""")
    mods = fx.root / 'Game/60/Mod/DX12/Mods/.Mods'
    # 真实发布目录中的收据必须属于当前任务，而不是同一 Mod 的旧发布者。
    for item, owner in [(40, 61), (41, 59)]:
        key = f'nexus-{item}-21'
        package = mods / (key + '.disable')
        package.mkdir(parents=True)
        (package / '.ssmt4-mod.json').write_text(json.dumps(dict(id=key, name='Mod', job_id=owner)))
    # 游戏正文的同名收据即使任务号正确，也不具备工作区发布资格。
    occupied = fx.root / 'Game/64/Mod/DX11/Mods/nexus-42-21'
    occupied.mkdir(parents=True)
    original = json.dumps(dict(id=occupied.name, name='Game content', job_id=63))
    occupied.joinpath('.ssmt4-mod.json').write_text(original)
    for task, game, folder in [(60, 'fixture-remote', 'Fixture'), (64, 'fixture-collision', 'Mod')]:
        receipt = dict(jobId=task, gameId=game, folder=folder, channel='cn', quality='full', version='1',
                       entry='game.exe', planSha256='0' * 64)
        (fx.root / 'Game' / str(task) / '.ssmt4-game.json').write_text(json.dumps(receipt, separators=(',', ':')))
    return occupied, original


def remote_mod(fx):
    job = enqueue_remote_mod(fx)
    occupied, original = seed_mod_publication(fx)
    with fx.host() as host:
        assert host.phase('61', 'complete')['name'] == '本次发布'
        assert host.phase('62', 'failed')['name'] == '存在旧副本'
        assert host.phase('63', 'failed')['error'] == 'MOD_WORKSPACE_BODY_CONFLICT'
        assert occupied.joinpath('.ssmt4-mod.json').read_text() == original
        assert not (fx.root / 'Game/64/Mod/.config').exists()
        assert not (occupied.parent / '.Mods').exists()
        assert not host.value('list', scope='active')['items']
        settled = {item['jobId'] for item in host.value('list', scope='history')['items']}
        assert {job, '61', '62', '63'} <= settled


def main(case, binary):
    with TemporaryDirectory() as directory:
        root = Path(directory)
        fx = Fixture(binary, root / 'home', root / 'http')
        fx.http.mkdir(exist_ok=False)
        with serving(fx.http):
            seed(binary, fx.home, fx.http)
            exercise(fx, case)


def exercise(fx, case):
    # 强杀路径与常规路径共享同一套资源和传输，不复制下载实现。
    cases = dict(transfers=transfers, missing_routes=missing_routes, network_pause=network_pause, installation=installation, cancellations=cancellations,
                 packages=package_cases, ownership=ownership, clear_history=clear_history,
                 migoto_cached=migoto_cached, migoto_renumbered=migoto_renumbered, remote_mod=remote_mod)
    if case in cases:
        return cases[case](fx)
    return crash_points(fx, case)


if __name__ == '__main__':
    main(sys.argv[1], Path(sys.argv[2]).resolve())
