"""通过真实宿主、SQLite 和回环发行媒体验证托管补件。"""

from hashlib import sha256
import json
import subprocess

from download.seed import environment
from game import patcher_pak
from game.cases import enqueue
from game.maintenance import install
from game.rules import DECK_RULE, change_rules, perform
from game.seed import ENTRY, FOLDER, GAME, TREE, Media, encoded, package, release, seed
from game.update_sophon import frame, release_with_blocks
from game.volume_recovery import wizard
from support.host import until

PREVIEW, APPLY, CANCEL, FILES = 'repairPreview', 'repairApply', 'repairCancel', 'repairFiles'
CURSOR = '媒体/CursorHi@1.25x.png'
VOLUME = '媒体/volume.dat'


def status(host):
    return host.value('gameStatus', gameId=GAME)['repair']


def phase(host, *expected):
    # 检查和应用中的瞬时进度不能用来判定最终补件能力。
    row = until(lambda: status(host), lambda r: r and r['phase'] not in ('checking', 'applying'))
    assert row['phase'] in expected and 'progress' not in row, row
    return row


def preview(host, key, *expected):
    # 预览异步落地；后续请求必须绑定本次预览的票据和原安装。
    host.value(PREVIEW, **key)
    row = phase(host, *expected)
    assert row['jobId'] == key['jobId'], row
    return {**key, 'token': row['token']}, row


def scoped(host, op, fields):
    # 票据本身不能将补件授权迁移到另一游戏或同一游戏的另一代安装。
    for key in (dict(gameId='other-game'), dict(jobId=str(int(fields['jobId']) + 1))):
        assert 'value' not in host.reply(op, **{**fields, **key}), (op, key)


def setup(fx, host, quality):
    job = install(host, quality)
    # 等任务缓存实际退役，避免通过测试刚装完后尚存的下载介质补件。
    until(lambda: fx.retired(job))
    key = dict(gameId=GAME, jobId=job)
    parent = fx.root / 'Game' / job
    return key, parent, parent / FOLDER


def sophon(fx):
    seed(fx, wizard=release_with_blocks)
    with fx.host() as host:
        key, parent, body = setup(fx, host, 'blocks')
        even = b'one download, two outputs'
        # 两个路径曾共享压缩块；缺一个不意味着要覆盖已经存在的另一个。
        save = body / 'player.sav'
        save.write_bytes(b'save')
        prefs = parent / 'Prefix/prefs.ini'
        prefs.write_bytes(b'custom settings')
        entry, voice = body / ENTRY, body / 'Voice/b.bin'
        before = {p: (p.stat().st_ino, p.read_bytes()) for p in (save, prefs, entry, voice)}
        registration = fx.query('SELECT * FROM game_installations WHERE game_id=?', (GAME,))
        # 成功的补件不能另造一次安装登记，也不能用新登记替代原任务。
        missing = body / 'Data/a.bin'
        missing.unlink()
        hits = {key: len(fx.requests(key, method='GET')) for key in ('asset6', 'asset7')}
        attempt, row = preview(host, key, 'ready')
        assert (row['version'], row['missingFiles'], row['downloadBytes']) == ('1.0', 1, len(frame(even))), row
        assert host.value(FILES, **attempt, offset=0) == {'items': [{'path': 'Data/a.bin', 'kind': 'add'}], 'total': 1}
        # 预览只列出待补成员，不能预先下载或写入缺件路径。
        assert not missing.exists() and all(len(fx.requests(k, method='GET')) == n for k, n in hits.items())
        scoped(host, APPLY, attempt)
        scoped(host, CANCEL, attempt)
        scoped(host, FILES, {**attempt, 'offset': 0})
        host.value(APPLY, **attempt)
        assert phase(host, 'complete')['token'] == attempt['token']
        assert missing.read_bytes() == even
        assert len(fx.requests('asset7', method='GET')) > hits['asset7'] and len(fx.requests('asset6', method='GET')) == hits['asset6']
        assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in before.items())
        assert fx.query('SELECT * FROM game_installations WHERE game_id=?', (GAME,)) == registration
        preview(host, key, 'healthy')
        sophon_entry(host, key, (entry, missing, before[entry][1]))


def sophon_entry(host, key, members):
    entry, missing, original = members
    # 启动入口缺失时显示离线，但其他已签名成员仍可证明原本体。
    entry.unlink()
    assert not host.value('gameStatus', gameId=GAME)['installed']['online']
    attempt, row = preview(host, key, 'ready')
    assert row['missingFiles'] == 1 and host.value(FILES, **attempt, offset=0)['items'] == [{'path': ENTRY, 'kind': 'add'}]
    host.value(APPLY, **attempt)
    phase(host, 'complete')
    assert entry.read_bytes() == original
    # 等长却被改写的官方文件不能证明当前安装属于该发行版本。
    missing.unlink()
    patched = b'!' * len(entry.read_bytes())
    entry.write_bytes(patched)
    preview(host, key, 'insufficientEvidence')
    assert not missing.exists() and entry.read_bytes() == patched


def packed(fx):
    patcher_pak.setup(fx)
    path = patcher_pak.PACKED
    empty = '空 文件.txt'
    with fx.host() as host:
        key, _, body = setup(fx, host, patcher_pak.QUALITY)
        # 空文件需要发布，但不应给它发送任何媒体范围请求。
        for name in (path, empty):
            (body / name).unlink()
        before = len(fx.requests('asset8', method='GET'))
        attempt, row = preview(host, key, 'ready')
        assert row['missingFiles'] == 2 and row['downloadBytes'] == len(TREE[path]), row
        host.value(APPLY, **attempt)
        phase(host, 'complete')
        assert (body / path).read_bytes() == TREE[path] and (body / empty).read_bytes() == b''
        # 发布方容器的头部不在正文成员范围内，整包下载不能满足此断言。
        start = len(b'PatcherPak fixture header')
        assert fx.requests('asset8', method='GET')[before:] == [f'bytes={start}-{start + len(TREE[path]) - 1}']


def seed_overlays(fx):
    seed(fx)
    flags = b'usebitmap.flag content'
    (fx.http / 'flag.bin').write_bytes(flags)
    scenario = fx.http / 'scenario.json'
    sources = json.loads(scenario.read_bytes())
    sources['/flag'] = [dict(archive='flag.bin', repeat=True)]
    scenario.write_bytes(encoded(sources))
    port = (fx.http / 'ports').read_text().splitlines()[0]
    # 让规则从本地媒体安装新文件，同时停用原本体中已有的另一成员。
    change_rules(fx, DECK_RULE + f'''
[[risk_control.rules]]
action = "install"
path = "usebitmap.flag"
url = "http://127.0.0.1:{port}/flag"
size = {len(flags)}
sha256 = "{sha256(flags).hexdigest()}"
[[risk_control.rules]]
action = "disable"
path = "媒体/setup.exe"
''')
    # 启动前登记更新过的资源包；直接改资源字节不等于已接受新来源。
    subprocess.run([fx.binary, 'storage-bootstrap'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=10)


def overlays(fx):
    seed_overlays(fx)
    with fx.host() as host:
        key, _, body = setup(fx, host, 'tree')
        (body / CURSOR).unlink()
        obsolete, _ = preview(host, key, 'ready')
        # 规则状态在预览后变化，原票据不能继续写入正文。
        rules = host.value('previewRules', **key)
        assert perform(host, key['jobId'], 'applyRules', revision=rules['revision'])['phase'] == 'complete'
        assert host.value('previewRules', **key)['steamDeck']
        host.value(APPLY, **obsolete)
        phase(host, 'failed')
        snapshots = {p: (p.stat().st_ino, p.read_bytes()) for p in (body / 'usebitmap.flag', body / '媒体/setup.exe.disable')}
        # 补件保留规则生成和停用的文件，原 inode 不得被同内容副本替换。
        attempt, row = preview(host, key, 'ready')
        assert row['missingFiles'] == 1 and host.value(FILES, **attempt, offset=0)['items'] == [{'path': CURSOR, 'kind': 'add'}]
        host.value(APPLY, **attempt)
        phase(host, 'complete')
        assert (body / CURSOR).read_bytes() == TREE[CURSOR] and not (body / '媒体/setup.exe').exists()
        assert all((p.stat().st_ino, p.read_bytes()) == state for p, state in snapshots.items())
        preview(host, key, 'healthy')


def conflicts(fx):
    seed(fx)
    with fx.host() as host:
        key, _, body = setup(fx, host, 'tree')
        missing = body / CURSOR
        missing.unlink()
        attempt, _ = preview(host, key, 'ready')
        # 预览后的空路径即使被写入正确字节，仍需重新确认，不能覆盖新对象。
        missing.write_bytes(TREE[CURSOR])
        ino = missing.stat().st_ino
        hits = len(fx.requests('asset2', method='GET'))
        host.value(APPLY, **attempt)
        phase(host, 'failed')
        assert len(fx.requests('asset2', method='GET')) == hits and missing.stat().st_ino == ino
        missing.unlink()
        attempt, _ = preview(host, key, 'ready')
        # 更换本体根目录也会使票据失效；旧目录和新同名目录都不该写入。
        moved = body.rename(body.with_name('original directory'))
        body.mkdir(mode=0o700)
        host.value(APPLY, **attempt)
        phase(host, 'interrupted', 'failed')
        assert not list(body.iterdir()) and not (moved / CURSOR).exists()
        assert len(fx.requests('asset2', method='GET')) == hits
        body.rmdir()
        preview(host, key, 'insufficientEvidence')
        missing = moved.rename(body) / CURSOR
        # 把资源包移出活动搜索路径，而不是改写本体或销毁发行数据。
        offline = (fx.root / 'resource/Game' / FOLDER).rename(fx.home / 'offline resource package')
        preview(host, key, 'insufficientEvidence')
        assert offline.is_dir() and not missing.exists() and (body / ENTRY).read_bytes() == TREE[ENTRY]


def retarget(fx, newer):
    rules = json.loads((fx.http / 'scenario.json').read_bytes())
    media = Media(fx.http, (fx.http / 'ports').read_text().splitlines()[0], rules=rules)
    target = release('tree', [media.asset(item) for item in newer.items()], dict(kind='files'))
    target['selection']['version'] = '2.0'
    # 重新登记整个发行包，旧宿主冻结的版本与新来源由不同进程观察。
    package(fx.root / 'resource/Game' / FOLDER, [target])
    (fx.http / 'scenario.json').write_bytes(encoded(media.rules))
    subprocess.run([fx.binary, 'storage-bootstrap'], cwd=fx.home, env=environment(fx.home),
                   check=True, stdout=subprocess.PIPE, timeout=10)


def retired(fx):
    seed(fx)
    with fx.host() as host:
        key, _, body = setup(fx, host, 'tree')
        retired_file = body / CURSOR
        retired_file.unlink()
        attempt, _ = preview(host, key, 'ready')
    previous = len(fx.requests('asset2', method='GET'))
    new = {ENTRY: b'official 2.0 executable', '媒体/setup.exe': TREE['媒体/setup.exe']}
    retarget(fx, new)
    with fx.host() as host:
        state = host.value('gameStatus', gameId=GAME)
        assert state['options']['releases'][0]['version'] == '2.0', state
        # 即使本体尚未更新，发行来源换代也须使旧票据失效。
        host.value(APPLY, **attempt)
        phase(host, 'failed')
        preview(host, key, 'insufficientEvidence')
        assert not retired_file.exists() and len(fx.requests('asset2', method='GET')) == previous
        # 模拟用户已更新到新本体；补件应识别新发行，但不能改写旧安装登记。
        (body / ENTRY).write_bytes(new[ENTRY])
        preview(host, key, 'healthy')
        assert status(host)['version'] == '2.0'
        missing = body / '媒体/setup.exe'
        missing.unlink()
        attempt, row = preview(host, key, 'ready')
        assert row['version'] == '2.0' and row['missingFiles'] == 1, row
        # 退役文件不在新版本的补件清单中，旧媒体也不能被再次请求。
        assert host.value(FILES, **attempt, offset=0)['items'] == [{'path': '媒体/setup.exe', 'kind': 'add'}]
        host.value(APPLY, **attempt)
        phase(host, 'complete')
        assert missing.read_bytes() == new['媒体/setup.exe'] and not retired_file.exists()
        assert len(fx.requests('asset2', method='GET')) == previous
        assert (body / ENTRY).read_bytes() == new[ENTRY]
        assert host.value('gameStatus', gameId=GAME)['installed']['version'] == '1.0'


def restart(fx):
    tree = seed(fx, gate=True)
    gate, reached = (fx.http / f'body.{state}' for state in ('release', 'reached'))
    # 初装放行媒体；仅拦住后续补件，才能观察正在进行的真实下载。
    gate.touch()
    with fx.host() as host:
        key, _, body = setup(fx, host, 'tree')
        missing = body / VOLUME
        missing.unlink()
        gate.unlink()
        reached.unlink(missing_ok=True)
        attempt, _ = preview(host, key, 'ready')
        host.value(APPLY, **attempt)
        until(reached.exists)
        # 在媒体响应被拦截时请求取消，避免将下载结束误判为成功取消。
        host.value(CANCEL, **attempt)
        assert phase(host, 'cancelled')['token'] == attempt['token']
        assert not missing.exists()
        # 已取消的票据不能被再次消费；第二轮必须重新预览。
        assert 'value' not in host.reply(APPLY, **attempt)
        reached.unlink()
        attempt, row = preview(host, key, 'ready')
        assert row['downloadBytes'] == len(tree[VOLUME])
        host.value(APPLY, **attempt)
        until(reached.exists)
        # 等宿主确认已经进入下载再强杀；重开不能偷偷继续发布。
        until(lambda: status(host), lambda r: r.get('progress', {}).get('stage') == 'downloading')
        host.crash()
    assert not missing.exists()
    gate.touch()
    with fx.host() as host:
        # 中断必须保留原票据，但只有显式应用才允许继续补件。
        assert phase(host, 'interrupted')['token'] == attempt['token']
        assert not missing.exists()
        host.value(APPLY, **attempt)
        assert phase(host, 'complete')['token'] == attempt['token']
        assert missing.read_bytes() == tree[VOLUME]


def publisher(fx):
    seed(fx, wizard=wizard)
    with fx.host() as host:
        job = enqueue(host, 'wizard')
        host.phase(job, 'awaiting_installer')
        plan_bytes = (fx.folder(job) / 'plan.json').read_bytes()
        # 正式宿主生成并认证向导计划；夹具不执行第三方安装程序。
        host.value('cancel', jobId=job)
        host.phase(job, 'cancelled')
        key, parent, body = setup(fx, host, 'tree')
    # 模拟向导已登记的结果：复用真实发布的目录身份，不在 CI 启动第三方界面。
    # 根收据和两份业务登记使用同一计划摘要，排除仅因摘要不符而拒绝的情况。
    plan, digest = json.loads(plan_bytes), sha256(plan_bytes).hexdigest()
    saved = parent / '.ssmt4-game.json'
    receipt = json.loads(saved.read_bytes())
    receipt.update(quality=plan['quality'], version=plan['version'], planSha256=digest)
    saved.write_bytes(encoded(receipt))
    with fx.writer() as db, db:
        args = (plan['quality'], plan['version'], digest, key['jobId'])
        assert db.execute('UPDATE game_installations SET quality=?,version=?,plan_sha256=? WHERE job_id=?', args).rowcount == 1
        assert db.execute('UPDATE game_installed_metadata SET plan_sha256=?,plan_bytes=? WHERE job_id=?',
                          (digest, plan_bytes, key['jobId'])).rowcount == 1
    with fx.host() as host:
        # 有安装器的计划不等于有逐文件补件证据，即使本体存在活跃入口。
        (body / CURSOR).unlink()
        attempt, row = preview(host, key, 'publisherOnly')
        assert 'version' not in row and 'downloadBytes' not in row
        assert 'value' not in host.reply(APPLY, **attempt)
        assert (body / ENTRY).read_bytes() == TREE[ENTRY] and not (body / CURSOR).exists()
