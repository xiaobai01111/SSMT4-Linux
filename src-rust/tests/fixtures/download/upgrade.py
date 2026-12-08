"""用真实宿主分别验证两种重启：从活动文件续传，以及用户移开不兼容库后重建。"""

from contextlib import contextmanager
from hashlib import sha256
import json
import os
import subprocess

import game.seed as game
from cache.game_scan import PARTS
from cache.manual_clean import add, checked_preview, confirm_and_rescan, preview
from cache.resource_scan import helper as resource
from cache.space_scan import start
from download.assets import default_asset
from support.host import until
from download.packages import helper, target
from download.seed import BLOCK, FIRST, SECOND, environment, read_snapshot, seed_kind
from game.cases import enqueue, installed

RELEASE = 'proton.paused'
RETAINED = default_asset('dxvk.ready')
REPLACEMENT_SOURCE = """version = 1
[api]
github_releases = "https://replacement.example.test/api"
[[sources]]
id = "{family}"
provider = "github_releases"
repo = "fixture/relocated"
assets.x86_64 = ["{{tag}}.tar.gz"]
"""


def identity(path):
    # 用 lstat 比对目录项本身；同名链接即便指向原文件也不是已登记的对象。
    stat = path.lstat()
    return [stat.st_dev, stat.st_ino]


def paused_files(fx, job):
    record = fx.job(job)
    transfer = fx.transfer(job)
    # 上下层按安装编号绑定，但还须分别核对冻结附件、种类和暂停意图。
    assert (record['id'], record['kind'], record['release_id'], record['phase']) == (
        int(job), 'proton', RELEASE, 'paused')
    assert (record['work_name'], record['release']['id']) == (job, RELEASE)
    key = transfer['key']
    assert key['task'] == int(job)
    assert key['number'] > 0
    assert (transfer['phase'], transfer['intent']) == ('paused', 'pause')
    assert transfer['job'] == dict(kind='proton', release_id=RELEASE, checksum=record['release']['checksum'])
    return staged_data(fx.folder(job), transfer), record, transfer


def staged_data(folder, transfer):
    # 独立根据夹具位置核对目标路径和目录 inode，不能用日志中的路径作为预期值。
    archive = folder / 'archive'
    assert not os.path.lexists(archive)
    assert bytes(transfer['path']) == os.fsencode(archive)
    assert transfer['location'] == [identity(folder), list(b'archive')]
    stage = transfer['stage']
    name = os.fsdecode(bytes(stage['name']))
    assert name.startswith('.ssmt4-download-')
    assert '/' not in name
    data = folder / name / 'data'
    assert (stage['directory'], stage['data']) == (identity(data.parent), identity(data))
    return data


def source_blocks(source, total):
    # 一次只保留一块参照正文，不把下载器的回执或暂存 data 当作预期摘要的来源。
    with source.open(mode='rb') as original:
        for offset in range(0, total, BLOCK):
            yield offset, original.read(BLOCK)


def missing_blocks(fx, transfer, saved):
    # 首块一定已确认，短尾块可能在暂停前并发写完；以停稳后的逐块回执决定续传请求。
    source = fx.http / 'proton.tar.gz'
    total = source.stat().st_size
    key = transfer['key']
    folder = fx.folder(key['task'])
    missing = set()
    confirmed = 0
    for offset, body in source_blocks(source, total):
        receipt = folder / f"block-{key['number']}-{offset}.json"
        if not receipt.exists():
            # HTTP Range 的末端包含最后一个字节，对短尾块不能直接加 BLOCK。
            missing.add(f'bytes={offset}-{offset + len(body) - 1}')
            continue
        block = json.loads(receipt.read_bytes())
        assert (block['key'], block['file']) == (key, transfer['stage']['data'])
        assert block['value'] == dict(offset=offset, length=len(body), digest=list(sha256(body).digest()))
        confirmed += len(body)
    assert FIRST not in missing
    assert SECOND in missing
    assert (confirmed, total) == (saved['received'], saved['total'])
    return missing


@contextmanager
def resumed_archive(fx, host, job):
    # 解包工人可在任意时刻开始，必须在放开下载前安好屏障，并在断言失败时解除。
    barrier = fx.home / 'hold-start'
    barrier.touch(exist_ok=False)
    try:
        (fx.http / f'{RELEASE}.release').touch()
        host.value('resume', jobId=job)
        until(fx.unpacked)
        assert fx.transfer(job)['phase'] == 'completed'
        yield fx.folder(job) / 'archive'
    finally:
        barrier.unlink()
    host.phase(job, 'complete')


def seed_other_install(fx):
    # 正式资源登记读取交付单。HTTP 规则在安装前合并，原组件的 Range 屏障继续有效。
    media = game.Media(fx.http, (fx.http / 'ports').read_text().splitlines()[0])
    tree = game.release('tree', [media.asset((game.ENTRY, game.TREE[game.ENTRY]))], dict(kind='files'))
    split = game.release('split', *media.archive(game.TREE))
    game.package(fx.root / 'resource/Game' / game.FOLDER, [tree, split])
    scenario = fx.http / 'scenario.json'
    pending = scenario.with_suffix('.tmp')
    original = json.loads(scenario.read_bytes())
    pending.write_bytes(game.encoded({**original, **media.rules}))
    pending.replace(scenario)
    assert game.GAME in {row['id'] for row in resource(fx, 'resource-update', 'games')}


def clear_other_install(fx, host, jobs):
    paused, other = jobs
    scan_id, status = start(host)
    assert status['phase'] == 'complete', status
    view = host.value('cachePage', scanId=scan_id, offset=0)
    assert view['next'] is None, view
    staged, = (row for row in view['items'] if row['taskId'] == paused and row['name'] == 'data')
    assert staged['state'] == 'InUse' and not staged['selectable'], staged
    archive, = (row for row in view['items'] if row['taskId'] == other and row['name'] == PARTS[0])
    assert archive['source'] == 'game_install' and archive['selectable'], archive
    confirmed = add(host, checked_preview(preview(host, scan_id, 'selected')), [archive])
    # 明确确认一个已发布分卷。另一卷、暂停归档和正式安装保持原状。
    confirm_and_rescan(host, (confirmed, scan_id), (1, 1, 1, 0, 0))
    media = fx.folder(other) / '游戏资源/媒体'
    assert not (media / PARTS[0]).exists() and (media / PARTS[1]).is_file()
    installed(fx, other, game.TREE)


def switch_proton_source(fx):
    # 切换活动清单会让目录缓存失效，但继续原任务必须使用已冻结的地址和摘要。
    source = fx.root / 'resource/Proton/sources.toml'
    source.write_text(REPLACEMENT_SOURCE.format(family=default_asset(RELEASE).family))


def paused_recovery(fx):
    seed_other_install(fx)
    with fx.host() as host:
        other = enqueue(host, 'split')
        host.phase(other, 'complete')
        until(lambda: fx.game(other)['settled'])
        job = fx.partial(host, RELEASE)
        host.value('pause', jobId=job)
        saved = host.phase(job, 'paused')
        data, record, transfer = paused_files(fx, job)
        missing = missing_blocks(fx, transfer, saved)
        assert fx.query('SELECT job_id FROM install_history WHERE job_id=?', (job,)) is None
        requests = fx.requests(RELEASE, method='GET')
        clear_other_install(fx, host, (job, other))
        # 同一真实宿主清理后仍能逐块核对暂停断点，并且没有额外请求暂停的附件。
        assert paused_files(fx, job) == (data, record, transfer)
        assert missing_blocks(fx, transfer, saved) == missing
        assert fx.requests(RELEASE, method='GET') == requests
        host.crash()
    switch_proton_source(fx)
    # 先冻结请求日志，再启动无屏障的生产宿主：仅检查继续后的日志尾部才有区分力。
    before = fx.requests(RELEASE, method='GET')
    assert before.count(FIRST) == 1
    assert SECOND in before, before
    # 重启前就打开暂存正文，防止重启时丢弃原文件再复用 inode，造成同一归档的假象。
    with data.open(mode='rb') as partial, fx.host() as host:
        restored = host.phase(job, 'paused')
        assert restored['received'] == saved['received']
        assert paused_files(fx, job) == (data, record, transfer)
        assert missing_blocks(fx, transfer, restored) == missing
        assert fx.requests(RELEASE, method='GET') == before
        with resumed_archive(fx, host, job) as archive:
            assert os.path.samestat(os.fstat(partial.fileno()), archive.lstat())
    # 仅允许额外的单字节表示探测；无 Range 的整包、重取已确认块和漏取缺块都要失败。
    requests = fx.requests(RELEASE, method='GET')
    after = [r for r in requests[len(before):] if r != 'bytes=0-0']
    assert sorted(after) == sorted(missing), (after, missing)
    assert requests.count(FIRST) == 1
    assert len(fx.unpacked()) == 1
    assert not os.path.lexists(fx.folder(job))
    check_recovered_history(fx, job, saved['total'])


def check_recovered_history(fx, job, total):
    # 同时核对真实安装树、业务库与新宿主枚举；仅收到 complete 不证明缓存可安全清理。
    requests = fx.requests(RELEASE, method='GET')
    assert fx.query('SELECT kind,release_id,phase,total_bytes,error FROM install_history WHERE job_id=?',
                    (job,)) == ('proton', RELEASE, 'complete', total, None)
    fx.installed(RELEASE, job)
    with fx.host() as host:
        history = host.value('list', scope='history')['items']
        item, = (row for row in history if row['kind'] == 'proton')
        assert (item['jobId'], item['releaseId'], item['phase']) == (job, RELEASE, 'complete')
        assert not host.value('list', scope='active')['items']
    assert fx.requests(RELEASE, method='GET') == requests
    assert len(fx.unpacked()) == 1


def reject_old_baseline(fx):
    # 用通用迁移历史的首版名称触发旧系列识别；不装载任何退役版本的产品 SQL。
    fx.script("""BEGIN;
        DELETE FROM refinery_schema_history WHERE version>1;
        UPDATE refinery_schema_history SET version=1,name='baseline' WHERE name='launcher';
        PRAGMA user_version=1;
        CREATE TABLE fixture_private_note(note TEXT);
        INSERT INTO fixture_private_note VALUES ('保留我的备份');
        COMMIT;""")
    original = fx.database.read_bytes()
    stamp = identity(fx.database)
    refusal = subprocess.run([fx.binary, 'download-center-host'], input=b'', capture_output=True,
                             cwd=fx.home, env=environment(fx.home), timeout=15)
    diagnostic = refusal.stderr.decode()
    assert refusal.returncode > 0, refusal
    assert '手动重建' in diagnostic and '备份并移开原 ssmt4.sqlite3' in diagnostic, diagnostic
    # 迁移失败必须留下同一数据库文件；逻辑值相同但原地重写也不接受。
    assert identity(fx.database) == stamp
    assert fx.database.read_bytes() == original
    assert fx.query('SELECT note FROM fixture_private_note') == ('保留我的备份',)
    return original


def install_before_rebuild(fx):
    with fx.host() as host:
        job = host.enqueue(RETAINED.id)
        host.phase(job, 'complete')
        fx.installed(RETAINED.id, job)
    actual = target(fx, RETAINED)
    requests = fx.requests(RETAINED.id)
    calls = fx.unpacked()
    assert requests
    assert len(calls) == 1
    # 先拿走来源包；新库若试图下载重装，既无法恢复正文，也会留下 HTTP 请求。
    offline = (fx.http / 'dxvk.zip').rename(fx.home / 'offline-dxvk.zip')
    assert offline.is_file()
    # 收据逐字节留证；重建后相同展示名并不能证明是同一受管安装。
    return job, identity(actual), (actual / '.ssmt4-dxvk.toml').read_bytes(), requests, calls


def remove_rediscovered(fx, saved):
    job, stamp, receipt, requests, calls = saved
    actual = target(fx, RETAINED)
    entry = fx.local(RETAINED.kind)[RETAINED.id]
    assert (entry['managed'], entry['missing'], entry['imported']) == (True, False, False)
    assert entry['path'] == str(actual)
    assert identity(actual) == stamp
    assert (actual / '.ssmt4-dxvk.toml').read_bytes() == receipt
    # 可从真实收据还原安装编号和冻结目录，却不能为已丢失的任务伪造完成历史。
    select = ('SELECT install_job,family_dir,version_dir FROM managed_installations '
              'WHERE kind=? AND release_id=?')
    key = (RETAINED.kind, RETAINED.id)
    assert fx.query(select, key) == (int(job), actual.parent.name, actual.name)
    assert fx.query('SELECT count(*) FROM install_history') == (0,)
    assert json.loads(helper(fx, (RETAINED.kind, 'remove', RETAINED.id)).stdout) is None
    # 正常卸载同时撤掉目录项和归属登记。两者任留其一都会影响下一次重建。
    assert not os.path.lexists(actual)
    remaining = fx.query(select, key)
    assert remaining is None
    assert RETAINED.id not in fx.local(RETAINED.kind)
    assert fx.query('SELECT count(*) FROM install_history') == (0,)
    assert fx.requests(RETAINED.id) == requests
    assert fx.unpacked() == calls


def unowned_archives(fx):
    # 旧工作目录及无所有者的十进制目录内均故意放入同名 archive，不能凭名字接管或清除。
    artifacts = (fx.root / 'work/proton/.install-job-1/archive', fx.folder('37') / 'archive')
    for path in artifacts:
        path.parent.mkdir(mode=0o700, parents=True)
        path.write_bytes(b'unowned archive')
    return {path: identity(path) for path in artifacts}


def check_baseline(fx):
    # 同时核对头版本与真实迁移名，不能把带有伪造版本号的空库误判为重建成功。
    version, = fx.query('PRAGMA user_version')
    first, count, last = fx.query("""SELECT (SELECT name FROM refinery_schema_history WHERE version=1),
                                          count(*),max(version) FROM refinery_schema_history""")
    assert first == 'launcher' and count == last == version
    shared_table = fx.query("SELECT name FROM sqlite_schema WHERE type='table' AND name='download_tasks'")
    assert shared_table == ('download_tasks',)
    obsolete = fx.query("SELECT name FROM sqlite_schema WHERE name IN ('fixture_private_note','game_tasks','launcher_installer_jobs')")
    assert obsolete is None


def rebuild(fx):
    artifacts = unowned_archives(fx)
    retained = install_before_rebuild(fx)
    upstream = read_snapshot(fx.root, 'proton')['catalog']['payload']
    original = reject_old_baseline(fx)
    backup = fx.database.rename(fx.home / 'user-backup.sqlite3')
    # 用户移开旧库后显式建库；宿主只从新库读取，不能自动补建缺失的数据库。
    subprocess.run([fx.binary, 'db', 'migrate'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=15)
    # 组件重登记由实际宿主完成，夹具不向新库写回旧安装历史。
    with fx.host() as host:
        check_baseline(fx)
        assert not host.value('list', scope='history')['items']
        remove_rediscovered(fx, retained)
        assert fx.query('SELECT count(*) FROM cache') == (0,)
        # 手动重建会丢失远程缓存；通过原夹具注入本地来源回执，再验证新下载。
        seed_kind(fx.binary, fx.home, ('proton', upstream))
        job = host.enqueue('proton.ready')
        host.phase(job, 'complete')
        fx.installed('proton.ready', job)
    assert fx.requests('proton.ready', method='GET')
    assert len(fx.unpacked()) == 2
    assert identity(fx.database) != identity(backup)
    assert backup.read_bytes() == original
    # 回收和重新创建同名文件不能算保留：逐一检查原 inode 及用户正文。
    for path, stamp in artifacts.items():
        assert identity(path) == stamp
        assert path.read_bytes() == b'unowned archive'
