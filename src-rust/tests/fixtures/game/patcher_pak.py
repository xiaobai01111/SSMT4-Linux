"""用真实 HTTP 成员和安装 IPC 核对混合本体，不接触已有游戏。"""

from hashlib import md5

from support.cut import syscall_cut
from support.host import Host, ready_socket
from game.maintenance import manage
from game.seed import ENTRY, FOLDER, GAME, TREE, release, seed


# 同一个目录同时有独立文件和分包成员，防止两个正文来源分别落到不同根。
LOOSE = '媒体/CursorHi@1.25x.png'
PACKED = '媒体/setup.exe'
QUALITY = 'patcher-pak'


def packed_asset(media, files):
    pack = bytearray(b'PatcherPak fixture header')
    members = []
    for name, body in files:
        digest = md5(body).hexdigest()
        members.append(dict(path=name, offset=len(pack), size=len(body), hash={'md5': digest}))
        # 在成员间留有无意义字节，测试区间必须既不偏移也不读到下一段。
        pack.extend(body)
        pack.extend(b'not part of the member')
    return media.asset(('PatcherPak/container.bin', bytes(pack))), members


def setup(fx, corrupt=False):
    def targets(media):
        # 第一个独立文件必须已移出缓存，才能验证在第二个 rename 前断开后的重放。
        assets = [media.asset((name, TREE[name])) for name in (LOOSE, ENTRY)]
        pack, members = packed_asset(media, ((name, TREE[name]) for name in (PACKED, '空 文件.txt')))
        if corrupt:
            # 整包下载可通过自身摘要；只篡改该成员的产物摘要，不掩盖错误在部署层。
            members[0]['hash']['md5'] = '0' * 32
        assets.append(pack)
        action = dict(kind='patcherpak', packs=[dict(asset=2, members=members)],
                      unpackedBytes=sum(member['size'] for member in members))
        return [release(QUALITY, assets, action)]

    return seed(fx, wizard=targets)


def enqueue(host):
    return host.value('enqueueGame', gameId=GAME, channel='cn', quality=QUALITY)['jobId']


def resumes_mixed_tree(fx, installed):
    setup(fx)
    # 暂停在候选根的第二次文件改名之前，不拦截下载暂存、日志或正式目录发布。
    def at_entry(call):
        path = call.path_at(2, 3)
        return path.name == ENTRY.rsplit('/', 1)[1] and 'candidate' in path.parts

    with syscall_cut('renameat2', at_entry, fx.launch) as (child, hit):
        host = Host(child, ready_socket(child.stdout))
        job = enqueue(host)
        hit()
        root = fx.folder(job)
        candidate = root / 'candidate' / FOLDER
        loose = (candidate / LOOSE).stat().st_ino
        packed = (candidate / PACKED).stat().st_ino
        # 成品内容仍私有；第二个文件没有移入，也没有提前签发收据。
        assert not (candidate / ENTRY).exists()
        assert not (fx.root / 'Game' / job).exists()
        host.crash()
    settled = fx.root / 'Game' / job / FOLDER
    requests = (fx.http / 'requests.jsonl').read_bytes()
    with fx.host() as host:
        host.phase(job, 'complete')
        installed(fx, job, TREE)
        assert ((settled / LOOSE).stat().st_ino, (settled / PACKED).stat().st_ino) == (loose, packed)
        checked = manage(host, job, 'verifyGame')
        assert checked['phase'] == 'complete' and checked['verifiedFiles'] == len(TREE), checked
    # 离线校验、恢复和结算都不应增加传输请求。
    assert requests == (fx.http / 'requests.jsonl').read_bytes()


def refuses_bad_member(fx):
    setup(fx, corrupt=True)
    with fx.host() as host:
        job = enqueue(host)
        failed = host.phase(job, 'failed')
        assert PACKED in str(failed), failed
        assert not (fx.root / 'Game' / job).exists()
        assert fx.query('SELECT count(*) FROM game_installations') == (0,)
