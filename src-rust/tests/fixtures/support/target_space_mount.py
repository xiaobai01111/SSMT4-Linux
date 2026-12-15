"""在独立 tmpfs 上耗尽真实块或 inode，不影响活动业务库所在卷。"""
from functools import partial
import json
import os
from pathlib import Path
import sqlite3
import sys
from tempfile import TemporaryDirectory

# -I 不会把脚本目录加入模块搜索路径。
sys.path.insert(0, str(Path(__file__).resolve().parent))
from readonly_mount import (
    Fixture, META, SETTLED, apply_after_database_commit, disable_migoto, image,
    migoto_value, mount_id, private_mount_namespace, restored_game, ro_query, tmpfs,
)


SPACE = 'dataRecovery.reason.targetSpaceInsufficient'
STEPS = 'SELECT id,action,target,done FROM steps ORDER BY ordinal'
ACCEPT = 'retained'


def reserve_blocks(scratch, remaining):
    available = os.statvfs(scratch)
    # 分配实际块而非写稀疏文件，确保内核看到的余量是真实的。
    with (scratch / 'padding').open(mode='wb') as out:
        os.posix_fallocate(out.fileno(), 0, (available.f_bavail - remaining) * available.f_frsize)


def fill_inodes(scratch):
    # 仅创建空文件耗尽 inode；特意保留数据块以区分两类阻断。
    for number in range(os.statvfs(scratch).f_favail):
        (scratch / str(number)).touch(exist_ok=False)
    full = os.statvfs(scratch)
    assert full.f_favail == 0 and full.f_bavail > 1, full


def fill(scratch, mode):
    if mode == 'inodes':
        return fill_inodes(scratch)
    remaining = int(mode == 'aggregate')
    reserve_blocks(scratch, remaining)
    full = os.statvfs(scratch)
    assert full.f_bavail == remaining and full.f_favail >= 4, full


def prepare_configs(f, ids):
    # 先登记可信版，再以同一 inode 写入外部版本作为待保全原件。
    paths = {key: f.games / f'{key}.conf' for key in ids}
    legacy = {key: f'version=2\ngame_id={key}\nquality=trusted\n'.encode() for key in ids}
    for key, path in paths.items():
        path.write_bytes(legacy[key])
    f.call()
    f.call('ui-migoto', 'save', data='{"enabled":true}')
    for key, path in paths.items():
        assert path.read_bytes() == legacy[key]
        path.write_bytes(legacy[key].replace(b'trusted', b'outside'))
    trusted = {key: restored_game(key) for key in ids}
    return paths, trusted, {key: image(path) for key, path in paths.items()}


def authorize(f, wanted):
    report = f.reply(META, 'check')
    rows = {(row['kind'], row['key']): row for row in report['items'] if row['source'] == 'trusted'}
    choices = []
    for key, action in wanted:
        row = rows[key]
        assert row['state'] == 'changed' and action in row['actions'], row
        choices.append({'id': row['id'], 'action': action})
    f.reply(META, 'plan', data=json.dumps({'reportId': report['reportId'], 'items': choices}))
    # 下方直接读索引，确保遇到阻断时确认的目标、操作和完成标记均未改变。
    return ro_query(f.index, STEPS)


def fail_apply(f, mode, fault):
    if mode == 'late':
        # 配额回归用例需要保留原始 stderr 中的内核 errno。
        return apply_after_database_commit(f, fault).decode()
    fault()
    return f.call(META, 'apply', failed=True).stderr


def archived_configs(volume):
    # 每份归档只允许有一个原件；同名归档不能靠字典覆盖悄悄消失。
    archives = {}
    for archive in volume.glob('.ssmt4-recovery-*'):
        original, = archive.iterdir()
        assert original.name not in archives, original
        archives[original.name] = image(original)
    return archives


def accepted_config(f):
    # 接受不改写现场，但可信视图必须已确认这份现场内容。
    accepted, = (row for row in f.reply(META, 'check')['items']
                 if (row['kind'], row['key'], row['source']) == ('config-game', ACCEPT, 'trusted'))
    assert accepted['state'] == 'consistent', accepted


def expect_blocked(f, mode, progress):
    blocked = ('publishing' if mode == 'late' else 'queued', SPACE)
    progress('status', blocked)
    progress('check', blocked)
    if mode == 'late':
        # 数据库提交后不能通过取消丢掉本轮发布进度。
        f.call(META, 'cancel', failed=True)


def mixed(f, mode, *, exhaust=fill):
    restore = ('demo', 'second') if mode == 'aggregate' else ('demo',)
    paths, trusted, originals = prepare_configs(f, (*restore, ACCEPT))
    db = f.config / 'ssmt4.sqlite3'
    disable_migoto(sqlite3.connect(db.as_uri() + '?mode=rw', uri=True))
    prior = f.heads()
    wanted = [*((('config-game', key), 'restore') for key in restore),
              (('migoto_global', '1'), 'restore'), (('config-game', ACCEPT), 'accept')]
    authorized = authorize(f, wanted)
    assert migoto_value(db) == 0

    def progress(command, expected, verified=False):
        rows = f.progress(command, expected)
        assert len(rows) == len(wanted)
        assert {(row['kind'], row['key'], row['verified']) for row in rows} == {(*key, verified) for key, _ in wanted}, rows

    def exhaust_target(scratch):
        exhaust(scratch, 'blocks' if mode == 'late' else mode)
        if mode == 'aggregate':
            # 每份候选单独只占一个 tmpfs 数据块，实际只剩一个块供两份候选使用。
            block_size = os.statvfs(scratch).f_frsize
            assert all(0 < len(trusted[key]) <= block_size for key in restore)

    progress('status', ('queued', None))

    # 断言必须在压力仍存在时读取；退出临时目录才允许释放块或额度。
    with TemporaryDirectory(prefix='.capacity-', dir=f.games) as directory:
        failure = fail_apply(f, mode, partial(exhaust_target, Path(directory)))
        expect_blocked(f, mode, progress)
        assert migoto_value(db) == int(mode == 'late'), mode
        assert {key: image(path) for key, path in paths.items()} == originals, mode
        assert ro_query(f.index, STEPS) == authorized, mode
        assert f.heads() == prior, mode
        assert not list(f.games.glob('.ssmt4-recovery-*')), mode

    # 腾出空间后直接执行原计划，确认接受项没有被误保全或改写。
    progress('apply', SETTLED, verified=True)
    progress('status', SETTLED, verified=True)
    assert migoto_value(db) == 1 and image(paths[ACCEPT]) == originals[ACCEPT], mode
    assert archived_configs(f.games) == {paths[key].name: originals[key] for key in restore}, mode
    assert all(paths[key].read_bytes() == trusted[key] for key in restore), mode
    accepted_config(f)
    return failure


def check_target(root, binary, mode):
    f = Fixture(root / mode, binary, True)
    with tmpfs(f.games, 'size=1m,nr_inodes=96,mode=0700', layers=2):
        # 业务库必须留在另一卷，不能由测试误伤源库来触发阻断。
        assert mount_id(f.games) != f.mount_id and f.games.stat().st_dev != f.config.stat().st_dev
        stats = os.statvfs(f.games)
        assert stats.f_blocks * stats.f_frsize == 1024**2 and stats.f_files == 96, stats
        mixed(f, mode)


if __name__ == '__main__':
    root, binary, parent_ns = sys.argv[1:]
    private_mount_namespace(parent_ns)
    for mode in ('blocks', 'inodes', 'aggregate', 'late'):
        check_target(Path(root), binary, mode)
