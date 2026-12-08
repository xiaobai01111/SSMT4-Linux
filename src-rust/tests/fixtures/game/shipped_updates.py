"""保留正式默认发布项；更新前后的正文与 HTTP 都只存在于临时 HOME。"""

from dataclasses import dataclass
from pathlib import Path
import json
import tomllib

from game.directory_import import launcher_fixture
from game.directory_update import APPLY, CHECK, assert_updated, check, phase, preview
from game.patcher_pak import packed_asset
from game.seed import ReleaseCatalog, fixture_path, prepared_packages, request_name, write_package
from game.update_sophon import block, component, output
from support.host import Fixture

GAMES = Path(__file__).resolve().parents[4] / 'resource/Game'
IN_PLACE = {'files', 'sophon', 'patcherpak'}
CHANGED, ADDED, EMPTY = 'Data/changed.pak', 'Data/added.pak', 'Data/empty.bin'
OLD = b'old body'
SAVE = b'not in target'


@dataclass(frozen=True)
class ShippedGame:
    fixture: Fixture
    target: dict
    files: dict
    assets: list

    def release(self):
        # 同一目标的后续确认继续使用原始发行选择，而不是读取运行中更新的索引。
        selection = self.target['selection']
        return selection['quality'], selection['version']

    def requests(self, method=None):
        # 读取真实 HTTP 日志；清单里存在目标地址不等于宿主请求过它。
        return {asset['path']: ranges for asset in self.assets
                if (ranges := self.fixture.requests(request_name(asset), method=method))}


def inert_installer(media, target):
    # 保留正式介质格式；即使宿主错误地尝试下载，也只能访问回环服务。
    sentinel = media.asset(('unsupported-media', b'must not be downloaded'))
    for asset in target['assets']:
        asset['urls'] = sentinel['urls']
    return [sentinel]


def local_media(media, target, files):
    kind = target['install']['kind']
    if kind == 'installer':
        return inert_installer(media, target)
    if kind == 'files':
        # 逐文件介质没有额外索引，请求直接绑定对应正文。
        target['assets'] = [media.asset(item) for item in files.items()]
        return target['assets']
    if kind == 'patcherpak':
        # 入口作为同包未变更成员；另一个成员和独立文件有各自的下载来源。
        files[EMPTY] = b''
        loose = media.asset((CHANGED, files[CHANGED]))
        pack, members = packed_asset(media, ((path, body) for path, body in files.items() if path != CHANGED))
        target['assets'] = [loose, pack]
        target['install'].update(packs=[dict(asset=1, members=members)], unpackedBytes=sum(m['size'] for m in members))
        return target['assets']
    assert kind == 'sophon', (target['gameId'], kind)
    assets, records = [], bytearray()
    # 清单顺序就是 HTTP 资产编号顺序；按同一次登记的帧构造索引引用。
    for path, body in files.items():
        asset, chunk = block(media, path, body)
        assets.append(asset)
        records.extend(output(path, body, chunk))
    # Sophon 的下载地址只从块索引解析，不能让整文件资产掩盖索引错误。
    target['assets'] = []
    target['install']['components'] = [component(media, bytes(records))]
    return assets


def seed_game(fx, media, numbered_folder):
    job, folder = numbered_folder
    source = (folder / 'sources.toml').read_bytes()
    config = tomllib.loads(source.decode())
    entries = config['entrypoints']
    index = json.loads(fixture_path(folder, entries['catalog']).read_bytes())
    # 按正式配置的现行默认项定位目标，不挑客户端更容易接受的测试版。
    channel, quality = config['default_channel'], config.get('default_quality', '')
    ref, = (r for r in index['releases'] if (r['selection']['channel'], r['selection']['quality']) == (channel, quality))
    target = json.loads(fixture_path(folder, ref['path']).read_bytes())
    assert target['selection'] == ref['selection'], ref
    prefix_entry = target['install'].get('prefixEntry')
    entry = 'Client/fixture.exe' if prefix_entry else target['entry']
    files = {entry: b'unchanged entry', CHANGED: b'new body', ADDED: b'new file'}
    assets = local_media(media, target, files)
    # 用正式配置和实际登记的媒体生成交付单；只有待下载正文被缩小。
    data = {'sources.toml': source, **media.companions}
    media.companions.clear()
    for key in ('icon', 'background'):
        if name := entries.get(key):
            data[name] = fixture_path(folder, name).read_bytes()
    write_package(fx.root / 'resource/Game' / folder.name, data, ReleaseCatalog(config['id'], [target]))
    if prefix_entry:
        # C: 收据证明官方启动器，不把它伪装成外部游戏目录里的本体入口。
        receipt = dict(jobId=job, gameId=config['id'], folder=folder.name, **target['selection'],
                       entry='C:/' + prefix_entry, planSha256='1' * 64)
        launcher_fixture(fx, receipt)
    return ShippedGame(fx, target, files, assets)


def zero_difference(host, key, quality):
    row = check(host, key, quality)
    assert (row['phase'], row['added'], row['replaced'], row['downloadBytes']) == ('complete', 0, 0, 0), row


def disk_files(root):
    return {p.relative_to(root).as_posix(): p.read_bytes() for p in root.rglob('*') if p.is_file()}


def member_get(case):
    pack, = case.target['install']['packs']
    member, = (m for m in pack['members'] if m['path'] == ADDED)
    start = member['offset']
    return {case.assets[pack['asset']]['path']: [f'bytes={start}-{start + member["size"] - 1}']}


def assert_gets(case, changes):
    gets = case.requests(method='GET')
    if case.target['install']['kind'] != 'patcherpak':
        assert gets.keys() == changes.keys(), gets
        return
    loose = gets.pop(CHANGED, [])
    # 独立文件允许先探测一个字节，但之后仍须获取长度正确的完整正文。
    if loose[:1] == ['bytes=0-0']:
        loose = loose[1:]
    assert loose in ([None], [f'bytes=0-{len(case.files[CHANGED]) - 1}']), loose
    assert gets == member_get(case), gets


def add_empty_member(host, bound, case):
    # 单独发布空成员时不建立任何网络响应或临时下载文件。
    key, root = bound
    (root / EMPTY).unlink()
    attempt, changes, size = preview(host, key, case.release())
    # 单独确认空成员，避免已下载的同包成员掩盖意外的介质选择。
    assert changes == {EMPTY: 'add'} and size == 0, (changes, size)
    assert not case.requests() and not (root / EMPTY).exists(), key
    host.value(APPLY, **attempt)
    assert_updated(host, bound, case.files)
    assert not case.requests(), key


def applies(host, bound, case):
    key, root = bound
    release = case.release()
    packed = case.target['install']['kind'] == 'patcherpak'
    zero_difference(host, key, release[0])
    entry = root / case.target['entry']
    original = entry.stat().st_ino
    if packed:
        add_empty_member(host, bound, case)
    # 不改版号；等长替换必须由正文摘要发现，已移走的文件只应出现在新增项里。
    (root / CHANGED).write_bytes(OLD)
    (root / ADDED).unlink()
    attempt, changes, size = preview(host, key, release)
    assert changes == {CHANGED: 'replace', ADDED: 'add'}, (key, changes)
    if packed:
        assert size == sum(len(case.files[path]) for path in changes), (key, size)
    else:
        assert size == sum(a['size'] for a in case.assets if a['path'] in changes), (key, size)
    # 用同一次预览确认修改；预览不能消费 HTTP 正文或事先覆盖用户文件。
    before = {**case.files, CHANGED: OLD, 'save.dat': SAVE}
    del before[ADDED]
    assert not case.requests() and disk_files(root) == before, key
    host.value(APPLY, **attempt)
    assert_updated(host, bound, case.files)
    # 包格式不能改变未更新入口的 inode，独立目录绑定仍指向原文件。
    assert entry.stat().st_ino == original, key
    assert_gets(case, changes)
    requests = case.requests()
    zero_difference(host, key, release[0])
    assert case.requests() == requests, key


def refuses(host, bound, case):
    key, root = bound
    reply = host.reply(CHECK, **key, quality=case.target['selection']['quality'])
    # 已有关联 C: 安装和独立绑定的拒绝阶段不同，但两者都不获准发布。
    prefix_entry = case.target['install'].get('prefixEntry')
    if prefix_entry:
        assert host.value('gameStatus', gameId=key['gameId'])['externalUpdate'] is None, key
    else:
        assert 'value' in reply, reply
        reply = phase(host, 'failed', game=key['gameId'])
        assert 'value' not in host.reply(APPLY, **key, token=reply['token']), reply
    # 必须是介质能力拒绝，而不是碰巧因无效清单、入口或网络失败。
    reason = reply.get('error', '')
    assert '不能原地更新' in reason, reply
    assert not case.requests(), key
    assert disk_files(root) == {**case.files, 'save.dat': SAVE}, key


def bind_case(host, case):
    target = case.target
    game = target['gameId']
    root = fixture_path(case.fixture.home / '已有游戏 库', game)
    # 起始正文在外部库；只把明确的更新目标交给宿主，不授予存档的归属。
    for name, body in case.files.items():
        path = fixture_path(root, name)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(body)
    (root / 'save.dat').write_bytes(SAVE)
    associated = bool(target['install'].get('prefixEntry'))
    entry = '' if associated else target['entry']
    host.value('bindGameDirectory', gameId=game, root=str(root), channel=target['selection']['channel'], entry=entry)
    imported = host.value('gameStatus', gameId=game)['imported']
    assert imported['associated'] == associated, imported
    return dict(gameId=game, jobId=imported['jobId']), root


def exercise(host, case):
    game, kind = case.target['gameId'], case.target['install']['kind']
    operation = applies if kind in IN_PLACE else refuses
    operation(host, bind_case(host, case), case)
    print(f'{game} ({kind}): {"原地更新并校验" if kind in IN_PLACE else "拒绝且正文不变"}', flush=True)


def run(fx):
    # 以 Game 的直接子目录为分母。缺失资源、缺失默认目标或新介质类型都不能静默跳过。
    folders = sorted(p for p in GAMES.glob('*') if p.is_dir())
    assert folders, f'请先检出完整游戏资源：{GAMES}'
    with prepared_packages(fx) as media:
        cases = [seed_game(fx, media, numbered_folder) for numbered_folder in enumerate(folders, 41)]
    with fx.host() as host:
        for case in cases:
            exercise(host, case)


def rejects_ignored_range(fx):
    with prepared_packages(fx) as media:
        case = seed_game(fx, media, (41, GAMES / 'Neverness to Everness'))
        assert case.target['install']['kind'] == 'patcherpak'
        _, pack = case.assets
        # 正常媒体登记不变，只让包体端点返回不支持范围的响应。
        media.rules['/' + request_name(pack)][0]['range'] = False
    with fx.host() as host:
        key, root = bind_case(host, case)
        (root / ADDED).write_bytes(OLD)
        original = disk_files(root)
        attempt, changes, size = preview(host, key, case.release())
        assert (changes, size) == ({ADDED: 'replace'}, len(case.files[ADDED])), (changes, size)
        assert not case.requests() and disk_files(root) == original, key
        # 忽略 Range 的镜像发送 200；应用必须中断且不能退回整包 GET。
        host.value(APPLY, **attempt)
        failed = phase(host, 'interrupted', game=key['gameId'])
        assert failed['token'] == attempt['token'] and failed['error'], failed
        assert case.requests(method='GET') == member_get(case), key
        assert disk_files(root) == original, key
