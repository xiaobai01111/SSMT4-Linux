"""为隔离的产品库留下真实的 SQLite 事务文件，供普通启动测试使用。"""

import argparse
from contextlib import closing
import os
from pathlib import Path
import signal
import sqlite3
import stat
from struct import unpack_from
import tempfile

# 这些行只属于本夹具；正常业务数据不能代替 WAL 或回滚日志中的见证值。
WAL_ROW = '/fixture/ac006-wal-only'
CACHE_KEY = 'ac006-hot-rollback-fixture:'
COUNT = 64
OLD = 'o' * 3000
NEW = 'n' * 3000
EXPIRES = 4102444800
JOURNAL_MAGIC = bytes.fromhex('d9d505f920a163d7')


def sidecar(db, kind):
    return db.with_name(f'{db.name}-{kind}')


def isolated_paths(db, home):
    tmp = Path(tempfile.gettempdir()).resolve()
    # 拒绝符号链接和非产品路径，避免下方的故障写入离开私有 HOME。
    if (tmp not in home.parents or home != home.resolve(strict=True)
            or db != home / '.SSMT4-Linux/config/ssmt4.sqlite3' or db != db.resolve(strict=True)):
        raise SystemExit('夹具只接受隔离的临时 HOME 中的 ssmt4.sqlite3')


def isolated_db(db):
    home = Path(os.environ['HOME'])
    isolated_paths(db, home)
    owner = home.stat()
    main = db.stat()
    # 即使路径正确，也不能通过其他硬链接改到临时 HOME 之外的文件。
    if (owner.st_uid != os.geteuid() or owner.st_mode & 0o077
            or not stat.S_ISREG(main.st_mode) or main.st_nlink != 1):
        raise SystemExit('夹具拒绝非私有 HOME 或非独立主库')


def require_no_sidecars(db):
    if any(os.path.lexists(sidecar(db, kind)) for kind in ('wal', 'shm', 'journal')):
        raise SystemExit('预置前或正常退出后不应有 SQLite 伴随文件')


def open_database(db, mode):
    return sqlite3.connect(f'{db.as_uri()}?mode={mode}', uri=True)


def baseline(db, mode):
    # 损坏页选在迁移历史中，不能被后续 WAL 帧或回滚页覆盖。
    with closing(open_database(db, 'ro&immutable=1')) as conn:
        assert conn.execute('PRAGMA quick_check').fetchall() == [('ok',)]
        version, = conn.execute('PRAGMA user_version').fetchone()
        assert version > 0
        root, = conn.execute("SELECT rootpage FROM sqlite_schema WHERE name='refinery_schema_history'").fetchone()
        size, = conn.execute('PRAGMA page_size').fetchone()
        assert conn.execute('SELECT count(*) FROM proton_imports WHERE path=?', (WAL_ROW,)).fetchone() == (0,)
    # 只读检查结束并关闭连接后再造回滚见证，不能持有会妨碍子进程的读锁。
    if mode == 'journal':
        # 回滚见证必须预先持久化，子进程才有旧值可写入日志。
        with closing(open_database(db, 'rw')) as conn, conn:
            assert conn.execute('PRAGMA journal_mode=DELETE').fetchone() == ('delete',)
            conn.execute('PRAGMA synchronous=FULL')
            conn.executemany('INSERT INTO cache(key,value,expires_at) VALUES(?,?,?)',
                             ((CACHE_KEY + str(i), OLD, EXPIRES) for i in range(COUNT)))
    return root, size


def write_transaction(db, mode):
    # 子进程在连接仍打开时被杀死，正常关闭会检查点或撤销事务。
    conn = open_database(db, 'rw')
    conn.execute('PRAGMA synchronous=FULL')
    if mode == 'wal':
        assert conn.execute('PRAGMA journal_mode=WAL').fetchone() == ('wal',)
        conn.execute('PRAGMA wal_autocheckpoint=0')
        with conn:
            inserted = conn.execute('INSERT INTO proton_imports(path) VALUES (?)', (WAL_ROW,))
            assert inserted.rowcount == 1
    else:
        assert conn.execute('PRAGMA journal_mode').fetchone() == ('delete',)
        conn.execute('PRAGMA cache_size=4')
        conn.execute('PRAGMA cache_spill=ON')
        # 强制小缓存溢写，使未提交的正文也进入主库，而不只是停留在连接内存。
        change = conn.execute('BEGIN IMMEDIATE').execute(
            'UPDATE cache SET value=? WHERE key GLOB ?', (NEW, CACHE_KEY + '*'))
        assert change.rowcount == COUNT and conn.in_transaction
    os.kill(os.getpid(), signal.SIGKILL)


def wal_pages(log, size):
    magic, _, frame_size = unpack_from('>3I', log)
    stride = size + 24
    assert magic in (0x377f0682, 0x377f0683) and frame_size == size
    assert len(log) > 32 and (len(log) - 32) % stride == 0
    # 最后一帧的非零数据库大小证明该事务已经提交。
    assert unpack_from('>I', log, len(log) - stride + 4)[0] > 0
    return {unpack_from('>I', log, offset)[0] for offset in range(32, len(log), stride)}


def synced_record_count(log, header):
    magic = log[header:header + 8]
    if magic == JOURNAL_MAGIC:
        count, = unpack_from('>I', log, header + 8)
        assert 0 < count < 0xffffffff
        return count
    # 尚未同步的末段没有魔数；调用者仍需核对其中的页。
    assert magic == b'\0' * 8
    return None


def journal_offsets(log, size, sector):
    header = 0
    while header < len(log):
        start = header + sector
        count = synced_record_count(log, header)
        if count is None:
            count, tail = divmod(len(log) - start, size + 8)
            assert count >= 0 and tail == 0
        end = start + count * (size + 8)
        assert end <= len(log)
        yield from range(start, end, size + 8)
        # 每段从扇区边界开始，但记录本身不保证按扇区对齐。
        header = (end + sector - 1) // sector * sector


def journal_pages(log, size):
    assert log.startswith(JOURNAL_MAGIC)
    _, _, original, sector, record_size = unpack_from('>5I', log, 8)
    assert record_size == size and 512 <= sector <= 65536
    pages = set()
    for offset in journal_offsets(log, size, sector):
        # 同一个原始页只能有一条撤销记录，后段不能覆盖前段证据。
        page, = unpack_from('>I', log, offset)
        assert 0 < page <= original and page not in pages
        pages.add(page)
    return pages


def prove_wal(db, log, main):
    assert main[18:20] == b'\x02\x02' and sidecar(db, 'shm').stat().st_size > 0
    # 业务行只能从 WAL 得到，不能靠已经检查点的主库通过测试。
    marker = WAL_ROW.encode()
    assert marker in log and marker not in main


def prove_journal(log, before, main):
    # 主库必须真的写入了未提交的值，且回滚日志中保有旧值。
    old, new = OLD.encode(), NEW.encode()
    assert new in main and new not in before and old in log
    assert len(main) == len(before)


def leave_hot_sidecar(db, mode):
    require_no_sidecars(db)
    pid = os.fork()
    if pid == 0:
        try:
            write_transaction(db, mode)
        finally:
            os._exit(1)
    # 子进程正常退出或报错时留下的文件不是所需的热日志。
    assert os.waitstatus_to_exitcode(os.waitpid(pid, 0)[1]) == -signal.SIGKILL


def damage_page(db, offset):
    with db.open('r+b', buffering=0) as file:
        file.seek(offset)
        assert file.write(b'\0') == 1
        os.fsync(file.fileno())


def seed(db, mode, damaged):
    root, size = baseline(db, mode)
    offset = (root - 1) * size
    before = db.read_bytes()
    leave_hot_sidecar(db, mode)
    main = db.read_bytes()
    log = sidecar(db, mode).read_bytes()
    if mode == 'wal':
        prove_wal(db, log, main)
        pages = wal_pages(log, size)
    else:
        prove_journal(log, before, main)
        pages = journal_pages(log, size)
    assert root > 1 and root not in pages and main[offset] in (5, 13)
    assert main[offset:offset + size] == before[offset:offset + size]
    # 日志未覆盖的同一页才可以故意破坏，避免回放替测试修好它。
    if damaged:
        damage_page(db, offset)


def verify(db, mode):
    # WAL 的持久提交不要求已做 checkpoint；回滚模式则只查主库，不能由本次查询完成回放。
    with closing(open_database(db, 'ro' if mode == 'wal' else 'ro&immutable=1')) as conn:
        assert conn.execute('PRAGMA quick_check').fetchall() == [('ok',)]
        if mode == 'wal':
            assert conn.execute('SELECT path FROM proton_imports WHERE path=?', (WAL_ROW,)).fetchall() == [(WAL_ROW,)]
        else:
            rows = conn.execute('SELECT key,value,expires_at FROM cache WHERE key GLOB ?', (CACHE_KEY + '*',))
            assert {key: (value, expires) for key, value, expires in rows} == {
                f'{CACHE_KEY}{i}': (OLD, EXPIRES) for i in range(COUNT)
            }


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('db', type=Path)
    parser.add_argument('mode', choices=('wal', 'journal'))
    parser.add_argument('health', choices=('healthy', 'damaged'))
    parser.add_argument('action', choices=('verify',), nargs='?')
    args = parser.parse_args()
    if args.action and args.health != 'healthy':
        parser.error('仅可核对已恢复的健康库')
    # 即使只读验证，也不能跳过 HOME 与主库身份检查。
    isolated_db(args.db)
    if args.action:
        return verify(args.db, args.mode)
    require_no_sidecars(args.db)
    seed(args.db, args.mode, args.health == 'damaged')


if __name__ == '__main__':
    main()
