"""在一次性 HOME 中测量生产宿主的游戏介质实际解绑，不计入夹具准备及盘点。

快速检查：python3 -B src-rust/tests/fixtures/cache_cleanup_throughput.py --quick
正式验收：python3 -B src-rust/tests/fixtures/cache_cleanup_throughput.py --volume /挂载点 --enforce
"""

import argparse
from contextlib import closing, suppress
from hashlib import md5
import json
import os
from pathlib import Path
from random import Random
import sqlite3
from struct import pack
import subprocess
from tempfile import TemporaryDirectory
from time import perf_counter, sleep

from cache_auto_clean import prepared
from cache_game_scan import PARTS, durable_plan
from cache_space_scan import start
from download_center_host import Fixture, serving
from game_install_cases import installed
from game_install_seed import TREE, seed


PROJECT = Path(__file__).resolve().parents[3]
SOURCE = 'game_install'
POLICY = dict(enabled=False, limitGiB=20, retentionDays=0, onStartup=False)
THRESHOLDS = {'large': 15, 'small': 20}
OPERATION_TIMEOUT = 120
RECEIPT_COLUMNS = (
    'path,member_id,base_identity,parent_identity,device,inode,byte_length,'
    'modified_seconds,modified_nanos,setup_sha256'
)


def writable_volume(candidate):
    volume = candidate.resolve()
    writable = volume.is_dir() and os.access(volume, os.W_OK | os.X_OK)
    if not writable:
        return None
    kind = subprocess.check_output(['stat', '-f', '-c', '%T', '--', volume], text=True).strip()
    return volume, kind


def select_volume(explicit, quick):
    # 不继承 TMPDIR，也不能把内存文件系统的成绩当作磁盘成绩。
    candidates = (explicit,) if explicit is not None else (PROJECT / 'target', Path.home())
    # 快速检查允许显式指定内存盘，但正式规模及默认选卷都要求磁盘。
    memory_allowed = explicit is not None and quick
    disks = filter(None, map(writable_volume, candidates))
    return next((disk for disk in disks if memory_allowed or disk[1] not in ('tmpfs', 'ramfs')), None)


def ensure_space(directory, sizes):
    space = os.statvfs(directory)
    block = space.f_frsize
    # 可用块须覆盖取整后的正文和每叶元数据，并为宿主事务预留空间。
    required = sum(((size + block - 1) // block + 1) * block for size in sizes)
    required += max(16 << 20, sum(sizes) // 20)
    available = space.f_bavail * block
    if available < required:
        raise OSError(f'卷空间不足：需要 {required} 字节，实际可用 {available} 字节：{directory}')
    # 文件系统不报告 inode 总数时，不能把零个可用 inode 当作空间不足。
    if space.f_files and space.f_favail < len(sizes) + 1024:
        raise OSError(f'卷 inode 不足：需要 {len(sizes) + 1024}，实际可用 {space.f_favail}：{directory}')


def materialize(path, size, body):
    output = path.open('xb')
    with output:
        if body is None:
            # 分卷不写无意义正文，但必须由文件系统真正预留数据块。
            os.posix_fallocate(output.fileno(), 0, size)
        else:
            written = output.write(body)
            assert written == size, path
            output.flush()
        # 写回完成后读取实际块数，避免延迟分配把逻辑长度误报为分配量。
        os.fsync(output.fileno())
        return os.fstat(output.fileno())


def allocate(parent, case, sizes):
    ensure_space(parent, sizes)
    device = parent.stat().st_dev
    rng = Random(0)
    files = {}
    for index, size in enumerate(sizes, 1):
        # 固定种子保持批次可复现，同时用不可压缩正文和散列名模拟 Sophon 下载块。
        body = rng.randbytes(size) if case == 'small' else None
        name = (f'{md5(body, usedforsecurity=False).hexdigest()}.zst' if body is not None
                else f'bulk.zip.{index:03d}')
        path = parent / name
        stat = materialize(path, size, body)
        assert (stat.st_dev, stat.st_nlink, stat.st_size) == (device, 1, size), path
        assert stat.st_blocks * 512 >= size, f'文件未完整分配：{path} {stat.st_blocks * 512}/{size}'
        files[path] = stat
    return files


def identity(path):
    stat = path.stat()
    # 宿主将目录设备号与 inode 保存为两个无符号小端整数。
    return pack('<QQ', stat.st_dev, stat.st_ino)


def fingerprint(stat):
    # 改名不改变 mtime，解绑后可能复用 inode；同时比较正文长度和 mtime。
    return stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns


def sqlite_i64(value):
    # 回执把无符号设备号和 inode 按原位模式保存为 SQLite 有符号整数。
    return value if value < 1 << 63 else value - (1 << 64)


def receipt(path, origin, stat):
    member, base_id, parent_id = origin
    device, inode, size, modified = fingerprint(stat)
    seconds, nanos = divmod(modified, 1_000_000_000)
    # 子传输固定来源编号；最后一列的内容摘要只属于无子编号的展开向导。
    return (path.as_posix(), member, base_id, parent_id, sqlite_i64(device), sqlite_i64(inode),
            size, seconds, nanos, None)


def published_members(db, task, job):
    rows = db.execute(f'SELECT {RECEIPT_COLUMNS} FROM game_media_receipts WHERE job_id=? ORDER BY path',
                      (job,)).fetchall()
    media = task / '游戏资源/媒体'
    base_id, parent_id = identity(media.parent), identity(media)
    assert len(rows) == len(PARTS), rows
    members = []
    for name, row in zip(PARTS, rows):
        path = media / name
        member = row[1]
        # 先核对真实发布回执，再给新增叶复用同一份业务终态与子编号。
        expected = receipt(path.relative_to(task), (member, base_id, parent_id), path.stat())
        assert member > int(job) and row == expected, row
        members.append(member)
    return members


def stage(fixture, job, scenario):
    case, sizes = scenario
    task = fixture.folder(job)
    base = task / '游戏资源'
    media = base / '媒体'
    parent = media if case == 'large' else base
    # 宿主已关闭；只给独立数据库新增逐件回执，正式游戏与发布标记不变。
    db = sqlite3.connect(f'{fixture.database.as_uri()}?mode=rw', uri=True)
    with closing(db), db:
        pragma = db.execute('PRAGMA foreign_keys=ON')
        assert pragma.execute('PRAGMA foreign_keys').fetchone() == (1,)
        members = published_members(db, task, job)
        files = allocate(parent, case, sizes)
        base_id, parent_id = identity(base), identity(parent)
        rows = (receipt(path.relative_to(task), (members[index % len(members)], base_id, parent_id), stat)
                for index, (path, stat) in enumerate(files.items()))
        inserted = db.executemany(
            f'INSERT INTO game_media_receipts(job_id,{RECEIPT_COLUMNS}) VALUES(?,?,?,?,?,?,?,?,?,?,?)',
            ((job, *row) for row in rows))
        assert inserted.rowcount == len(files), inserted.rowcount
    # 原件缺失的旧回执应被盘点跳过；这样清理计数必须来自此次新建的文件。
    for name in PARTS:
        (media / name).unlink()
    return files


def assert_unlinked(home, files):
    for path in files:
        assert not os.path.lexists(path), f'原文件名仍存在：{path}'
    # 仅原文件名消失不够，隔离目录中也不能留有改名后的同一物理文件。
    stamps = {fingerprint(stat) for stat in files.values()}
    for path in home.rglob('*'):
        # 宿主仍在运行，无关临时文件可能在枚举与读取元数据之间消失。
        with suppress(FileNotFoundError):
            assert fingerprint(path.lstat()) not in stamps, f'文件只发生改名，未解绑：{path}'


def clean_status(host, operation, deadline):
    while True:
        status = host.value('cacheCleanStatus', operationId=operation)
        assert status['operationId'] == operation, status
        if status['phase'] != 'cleaning':
            return status
        # 等待上限高于验收阈值，超时前仍可报告实际完成的慢批次。
        if perf_counter() >= deadline:
            raise TimeoutError(f'清理操作 {operation} 等待超时：{status}')
        sleep(.02)


def measure(fixture, files):
    count = len(files)
    allocated = sum(stat.st_blocks * 512 for stat in files.values())
    with fixture.host() as host:
        assert host.value('cachePolicy')['active'] == POLICY
        scan, report = start(host)
        assert (report['operationId'], report['phase'], report['issueCount']) == (scan, 'complete', 0), report
        # 只有游戏来源的可清理量有效；盘点不计入清理耗时。
        summary = host.value('cacheSummary', scanId=scan, source=SOURCE)
        assert summary['safeItems'] >= count and int(summary['safe']) >= allocated, summary
        preview = host.value('cachePreview', scanId=scan, mode='allUnused', source=SOURCE)
        assert (preview['items'], preview['files']) == (count + len(PARTS), count), preview

        # 从送出清理请求前计时，到同一批次的终态回执抵达为止，不计入重扫。
        started = perf_counter()
        operation = host.value('cacheCleanConfirm', previewId=preview['previewId'], confirmed=True)['operationId']
        status = clean_status(host, operation, started + OPERATION_TIMEOUT)
        elapsed = perf_counter() - started
        assert (status['phase'], status['issueCount']) == ('complete', 0), status
        # 两个真实传输空槽随同正文清理，不得把目录混入文件吞吐量。
        counts = tuple(status[key] for key in ('total', 'processed', 'deleted', 'skipped', 'failed'))
        assert counts == (preview['items'],) * 3 + (0, 0), status
        assert_unlinked(fixture.home, files)
    return elapsed, allocated, summary['safeItems']


def benchmark(args, case, sizes):
    device = args.volume.stat().st_dev
    # 两组各用独立 HOME；上一组清理后再分配下一组，不混用扫描快照。
    with TemporaryDirectory(prefix='cc-', dir=args.volume) as temp:
        base = Path(temp)
        assert base.stat().st_dev == device, base
        fixture = Fixture(args.binary, base / 'h', base / 'http')
        fixture.http.mkdir(mode=0o700)
        with serving(fixture.http):
            seed(fixture)
            # 业务宿主结算归档后退出，下一次启动才会激活新缓存策略。
            job = prepared(fixture, POLICY)
        plan = durable_plan(fixture, job)
        files = stage(fixture, job, (case, sizes))
        elapsed, allocated, safe = measure(fixture, files)
        # 解绑后既要保留正式游戏，也不能重写持久计划。
        installed(fixture, job, TREE)
        assert durable_plan(fixture, job) == plan

    threshold = THRESHOLDS[case]
    passed = elapsed <= threshold
    print(json.dumps(dict(case=case, source=SOURCE, filesystem=args.filesystem, volume=str(args.volume),
                          device=f'{os.major(device)}:{os.minor(device)}', fileCount=len(sizes),
                          logicalBytes=sum(sizes), allocatedBytes=allocated, safeItems=safe, deleted=len(files),
                          skipped=0, failed=0, elapsedSeconds=round(elapsed, 6), thresholdSeconds=threshold,
                          withinThreshold=passed, thresholdEnforced=args.enforce, standardScale=not args.quick),
                     ensure_ascii=False), flush=True)
    return passed


def arguments():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument('binary', nargs='?', type=Path, default=PROJECT / 'target/release/ssmt4-linux',
                        help='已构建的发布版二进制，默认 target/release/ssmt4-linux')
    parser.add_argument('--volume', type=Path, help='用于一次性 HOME 的现有目录，默认项目 target 或用户主目录')
    parser.add_argument('--quick', action='store_true', help='缩为 32 MiB、4 个分卷及 128 个小文件')
    parser.add_argument('--enforce', action='store_true', help='超出 15 秒（分卷）或 20 秒（小文件）则非零退出')
    args = parser.parse_args()
    if not __debug__:
        parser.error('必须启用断言，不能使用 Python -O')
    args.binary = args.binary.resolve()
    runnable = args.binary.is_file() and os.access(args.binary, os.X_OK)
    if not runnable:
        parser.error(f'找不到已构建的可执行文件：{args.binary}')
    disk = select_volume(args.volume, args.quick)
    if disk is None:
        parser.error('没有可用的磁盘目录，请使用 --volume 指定可写验收卷')
    args.volume, args.filesystem = disk
    return args


def main():
    args = arguments()
    # 不让继承的桌面日志管道指向实际应用会话。
    os.environ.pop('SSMT4_NATIVE_LOG_PIPE', None)
    large = [8 << 20] * 4 if args.quick else [10_000_000_000] * 10
    small = [(16 + index * 17 % 49) * 1024 for index in range(128 if args.quick else 10_000)]
    # 即使第一组超时也要输出第二组成绩，阈值只在两组结束后决定退出码。
    results = benchmark(args, 'large', large), benchmark(args, 'small', small)
    return int(args.enforce and not all(results))


if __name__ == '__main__':
    raise SystemExit(main())
