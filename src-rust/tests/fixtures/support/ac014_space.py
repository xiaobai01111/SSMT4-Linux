"""只耗尽恢复目标的独立临时卷，用正常命令验证原计划能否继续。"""
import json
import os
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

# 隔离模式不搜索脚本目录；只从固定的相邻路径加载夹具。
sys.path.insert(0, str(Path(__file__).resolve().parent))
from readonly_mount import (
    Fixture, META, MIGOTO_ENABLED, SETTLED, disable_migoto, image, migoto_value,
    private_mount_namespace, ro_query, tmpfs,
)
from target_space_mount import SPACE, fill, reserve_blocks


OPTIONS = 'size=2m,nr_inodes=128,mode=0700'
# 三类文件恢复与一行业务恢复放在同一计划，才会触发批次总量预检。
RESOURCE_KEYS = (
    ('program-sources', 'program'),
    ('resource-manifests', 'tree'),
    ('local-game-package', 'demo'),
    ('migoto_global', '1'),
)
# 媒体不是待还原字段，发布游戏条目时也不能改写这份原件。
RESOURCE_MEDIA = 'Game/Demo/icon.png'
ENTRIES = {
    'resource/sources.toml': b'version=1\nfiles=[]\nsources=[]\n',
    'resource/package.toml': b'schema_version=1\n[resources]\nresource=1\n',
    'SSMT4-Linux/sources.toml': b"version='1.0.0'\nsources=[]\n",
    'Game/Demo/sources.toml': b"version=7\ntype='game'\nid='demo'\ngame='Demo'\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n",
    'Game/Demo/manifests/index.json': b'{"targets":[]}',
    RESOURCE_MEDIA: b'\x89PNG\r\n\x1a\nfixture-media',
}


def seed_resources(f, volume):
    # 写完整资源树后让宿主登记可信版本，再修改每一类资源的有效字段。
    for path, raw in ENTRIES.items():
        target = volume / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_bytes(raw)
    f.call()
    f.call('ui-migoto', 'save', data='{"enabled":true}')
    for path, old, new in (
        ('resource/sources.toml', b'version=1', b'version=2'),
        ('resource/package.toml', b'resource=1', b'resource=2'),
        ('SSMT4-Linux/sources.toml', b'1.0.0', b'2.0.0'),
        ('Game/Demo/sources.toml', b"game='Demo'", b"game='Outside'"),
    ):
        (volume / path).write_bytes(ENTRIES[path].replace(old, new))


def resource_images(volume):
    # 失败后不允许任何候选把当前 inode 或原有内容换掉。
    return {path: image(volume / path) for path in ENTRIES}


def exhaust_resources(scratch, mode):
    if mode == 'aggregate':
        # 一两份清单可放入八个块，但这一批候选合起来不够。
        reserve_blocks(scratch, 8)
        assert os.statvfs(scratch).f_bavail == 8
    else:
        fill(scratch, mode)


def resource_settled(f, db):
    rows = f.progress('apply', SETTLED)
    assert len(rows) == 4 and all(row['verified'] for row in rows), rows
    assert migoto_value(db) == 1
    report = f.reply(META, 'check')
    # 确认可信视图已核对全部条目，不只检查 apply 返回的结算标记。
    assert {((row['kind'], row['key']), row['state']) for row in report['items']
            if row['source'] == 'trusted' and (row['kind'], row['key']) in RESOURCE_KEYS} == {
                (key, 'consistent') for key in RESOURCE_KEYS
            }


def exercise_resources(f, mode, volume):
    seed_resources(f, volume)
    db = f.config / 'ssmt4.sqlite3'
    edit = sqlite3.connect(db)
    disable_migoto(edit)
    assert migoto_value(db) == 0
    # 原件和头指针必须在拿到授权前保存，才能发现根本不应发生的发布。
    originals, prior = resource_images(volume), f.heads()
    f.plan(*RESOURCE_KEYS)

    with TemporaryDirectory(dir=volume) as scratch:
        exhaust_resources(Path(scratch), mode)
        f.call(META, 'apply', failed=True)
        rows = f.progress('status', ('queued', SPACE))
        assert len(rows) == 4 and not any(row['verified'] for row in rows), rows
        # 预检不足时，另一卷的数据库也不应被部分提交。
        assert migoto_value(db) == 0 and f.heads() == prior
        assert resource_images(volume) == originals
        assert not list(volume.rglob('.ssmt4-recovery-*'))

    resource_settled(f, db)
    assert image(volume / RESOURCE_MEDIA) == originals[RESOURCE_MEDIA]


def resource(f, mode):
    # 只在资源卷制造容量压力，不耗尽真实 HOME 或业务库所在卷。
    volume = f.home / '.SSMT4-Linux/resource'
    volume.mkdir(exist_ok=True)
    with tmpfs(volume, OPTIONS):
        exercise_resources(f, mode, volume)


def plan_rebuild(f, db):
    f.call()
    f.call('ui-migoto', 'save', data='{"enabled":true}')
    assert ro_query(db, MIGOTO_ENABLED) == [(1,)]
    # 整库无法读出时可以替换，但必须先保全这一份实际 inode 和字节。
    # 没有可读现状时只能走整库构建流程，不能先改写当前主库。
    db.write_bytes(b'not a SQLite database: temporary AC014 fixture')
    original, prior = image(db), f.heads()
    report = f.reply(META, 'check')
    selected, = [item['id'] for item in report['rebuild']['items']
                 if (item['kind'], item['key']) == ('migoto_global', '1')]
    blocker = report['rebuild'].get('blocker')
    assert blocker is None and selected, report
    f.reply(META, 'rebuild', data=json.dumps({'reportId': report['reportId'], 'items': [selected]}))
    assert image(db) == original
    return original, prior


def blocked_rebuild(f):
    error = f.call(META, 'apply', failed=True).stderr
    assert 'database or disk is full' in error.lower(), error
    status = f.reply(META, 'status')
    receipt = status.get('databaseRebuildReceipt')
    # 目标先耗尽时只能留在 queued，不能结算或发回执。
    assert status['pending'] and receipt is None, status
    assert status['planProgress'] == {'scope': 'database', 'phase': 'queued', 'items': [], 'blocker': SPACE}, status


def exercise_rebuild(f, volume):
    # 将活动配置定位到单独挂载的卷，恢复索引仍然可写。
    volume.mkdir(exist_ok=False)
    f.call('ui-storage', 'set', 'config', str(volume))
    db = volume / 'ssmt4.sqlite3'
    original, prior = plan_rebuild(f, db)

    with TemporaryDirectory(dir=volume) as scratch:
        fill(Path(scratch), 'blocks')
        blocked_rebuild(f)
        assert image(db) == original and f.heads() == prior

    settle_rebuild(f, db, original)


def settle_rebuild(f, db, original):
    settled = f.reply(META, 'apply')
    assert not settled['pending'] and settled['databaseRebuildReceipt'], settled
    assert db.stat().st_ino != original[0]
    assert ro_query(db, MIGOTO_ENABLED) == [(1,)]
    # 成功读取新库并不能证明原件没丢，仍要核对保全的旧主库身份与字节。
    originals = list(db.parent.glob('.ssmt4-recovery-db-*/original/ssmt4.sqlite3'))
    assert [image(path) for path in originals] == [original], originals


def rebuild(f):
    mounted = f.home / 'sqlite-volume'
    mounted.mkdir(exist_ok=True)
    with tmpfs(mounted, OPTIONS):
        exercise_rebuild(f, mounted / 'active')


if __name__ == '__main__':
    root, binary, parent_ns, case = sys.argv[1:]
    private_mount_namespace(parent_ns)
    if case == 'resources':
        for mode in ('blocks', 'inodes', 'aggregate'):
            resource(Fixture(Path(root) / mode, binary, True), mode)
    else:
        assert case == 'sqlite'
        rebuild(Fixture(Path(root) / case, binary, True))
