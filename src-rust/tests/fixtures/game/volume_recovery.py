"""在独立 HOME 里保留真实下载对象，只模拟旧启动器写下的设备号。"""

from contextlib import contextmanager
from hashlib import sha256
from itertools import chain
import json
from struct import pack, pack_into

from download.archives import pe
from game.seed import ENTRY, TREE, encoded, release, seed


@contextmanager
def rewrite_json(path):
    # 校验失败时保留原夹具，不能把部分改写当作完整的旧版记录。
    record = json.loads(path.read_bytes())
    yield record
    path.write_bytes(encoded(record))


def previous_device(fx):
    # 卷和根 inode 来自生产宿主，模拟改号不改变正在使用的测试文件系统。
    path, = (fx.root / 'locations').glob('download-volume-*')
    device = fx.root.stat().st_dev
    old = device ^ 1
    with rewrite_json(path) as witness:
        assert device in witness['devices']
        witness['devices'] = [old]
    return old


def renumber_parent(fx, job, phase=None):
    old = previous_device(fx)
    parent = fx.game(job)
    parent['directory'][:8] = old.to_bytes(8, 'little')
    if phase is not None:
        parent['phase'] = phase
    # 只写测试数据库；保留已提交的计划、任务号、inode 及用户意图。
    text = encoded(parent).decode()
    with fx.writer() as db, db:
        row = db.execute("UPDATE download_tasks SET record=? WHERE kind='game' AND job_id=?", (text, int(job)))
        assert row.rowcount == 1
    return old


def stamp_transfer(record, old):
    record['location'][0][0] = old
    # retired 在没有待回收代时不落盘；stage 也允许为 null。
    stages = (record['stage'], record.get('retired'))
    for stage in stages:
        if stage is not None:
            stage['directory'][0] = stage['data'][0] = old


def renumber_receipts(folder, old):
    # 回执仍绑定原文件和原代，只替换身份中的设备号。
    for path in chain(folder.glob('layout-*.json'), folder.glob('block-*.json')):
        with rewrite_json(path) as proof:
            proof['file'][0] = old


def renumber_transfer(path, old, legacy_conflict):
    with rewrite_json(path) as record:
        stamp_transfer(record, old)
        conflict = legacy_conflict and record['phase'] == 'paused'
        if conflict:
            # 模拟旧宿主先因父设备号封存子任务，随后才放弃启动下载服务。
            record.update(phase='recovery_conflict', error='游戏父任务与编号或目录身份不符')
    renumber_receipts(path.parent, old)
    return conflict


def renumber_transfers(folder, old, legacy_conflict=False):
    conflicts = []
    for path in (folder / 'transfers').glob('*/transfer.json'):
        if renumber_transfer(path, old, legacy_conflict):
            conflicts.append(path)
    return conflicts


def interrupted_pause(fx, job):
    old = renumber_parent(fx, job)
    conflicts = renumber_transfers(fx.folder(job), old, legacy_conflict=True)
    assert conflicts, '夹具须有至少一条被旧宿主封存的子任务'
    return conflicts


def wizard_image():
    # 在原 PE 头夹具上声明一个节和入口；不运行安装器，无需 Proton 或显示器。
    image = bytearray(pe(0x14c, flags=2))
    pack_into('<H', image, 0x86, 1)
    pack_into('<I', image, 0xa8, 0x1000)
    pack_into('<H', image, 0xdc, 2)
    section = 0x98 + 224
    pack_into('<III', image, section + 12, 0x1000, 16, 480)
    pack_into('<I', image, section + 36, 0x2000_0020)
    return bytes(image)


def wizard(media):
    action = dict(kind='installer', setup='setup.exe', entrySha256=sha256(TREE[ENTRY]).hexdigest())
    return [release('wizard', [media.asset(('setup.exe', wizard_image()))], action)]


def seal_for_one_file(path, device):
    # 向导夹具只有一个文件，不模拟任意树的遍历与排序；实际封印也要先匹配。
    stat = path.stat()
    name = path.name.encode()
    stamps = (device, stat.st_ino, stat.st_mode, stat.st_size,
              *divmod(stat.st_mtime_ns, 10**9), *divmod(stat.st_ctime_ns, 10**9))
    return list(sha256(pack('<Q', len(name)) + name + pack('<8Q', *stamps)).digest())


def rewind_wizard(folder, old):
    setup = folder / '游戏资源' / 'setup.exe'
    with rewrite_json(folder / 'deploy.json') as journal:
        assert journal['step'] == 'installer_ready' and journal['seal'] == seal_for_one_file(setup, setup.stat().st_dev)
        journal.update(step='reserved', seal=seal_for_one_file(setup, old))
        # 部署日志的身份是小端字节；介质证据保留原来的整数数组格式。
        device = old.to_bytes(8, 'little')
        for field in ('task', 'games', 'prefix', 'game', 'media'):
            journal[field][:8] = device
        journal['candidate']['inode'][:8] = device


def renumber_installer_evidence(folder, old):
    with rewrite_json(folder / 'installer-media.json') as evidence:
        for identity in (*evidence['roots'], evidence['image']):
            identity[0] = old


def awaiting_wizard(fx, enqueue):
    seed(fx, wizard=wizard)
    with fx.host() as host:
        job = enqueue(host, 'wizard')
        host.phase(job, 'awaiting_installer')
        details = host.value('installerDetails', jobId=job)
    folder = fx.folder(job)
    # 在已有安装器证据、尚未结算准备阶段的位置重放；必须校验原卷号生成的封印。
    old = renumber_parent(fx, job, phase='verifying')
    renumber_transfers(folder, old)
    rewind_wizard(folder, old)
    renumber_installer_evidence(folder, old)

    # 对照完整的 HTTP 记录，防止用重新下载的相同字节冒充原介质。
    requests = (fx.http / 'requests.jsonl').read_bytes()
    # 发布窗口必须停在等待确认，不得把已有安装介质当作任意再次运行的授权。
    with fx.host() as host:
        host.phase(job, 'awaiting_installer')
        assert host.value('installerDetails', jobId=job) == details
        assert not (folder / 'installer-attempt.json').exists()
        assert not (fx.root / 'Game' / job / 'Prefix/drive_c').exists()
    assert (fx.http / 'requests.jsonl').read_bytes() == requests
