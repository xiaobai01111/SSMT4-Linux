"""AC-014：仅在一次性、无网络且无共享盘的 x86_64 QEMU/KVM initramfs 来宾执行。

来宾内以 root 运行：python3 -IB target_quota_guest.py /guest/path/ssmt4-linux
启动参数须含 rdinit=/init ssmt4.ac014_guest=1；只挂载 proc、sysfs、devtmpfs，
不接入网卡、块设备、宿主共享目录或真实 HOME。需要 CONFIG_TMPFS_QUOTA=y、
Python 3、mount/umount/findmnt/setpriv，以及同目录的两份挂载夹具。仅来宾
root 配置私有 tmpfs；实际额度读取、触限探针与 Rust 恢复器均以无能力 UID 1000 运行。
"""
from contextlib import ExitStack, contextmanager
import ctypes
import errno
import os
from pathlib import Path
import subprocess
import sys
from tempfile import TemporaryDirectory

# -I 不会把脚本目录加入模块搜索路径。
sys.path.insert(0, str(Path(__file__).resolve().parent))
from readonly_mount import DROP, Fixture, directory_fd, tmpfs, unmount
from target_space_mount import mixed

UID = 1000
ACTOR = [*DROP[:-1], f'--reuid={UID}', f'--regid={UID}', '--clear-groups', '--']
LIMIT_KIB = 4
OPTIONS = f'size=1m,nr_inodes=96,mode=0700,uid={UID},gid={UID},usrquota'
LIBC = ctypes.CDLL(None, use_errno=True)
LIBC.syscall.restype = ctypes.c_long


# 内核 ABI 中这些值的单位不同：限制是 KiB，已用空间是字节。
class Dqblk(ctypes.Structure):
    _fields_ = [(name, ctypes.c_uint64) for name in
                ('hard', 'soft', 'used', 'ihard', 'isoft', 'inodes', 'btime', 'itime')] + [('valid', ctypes.c_uint32)]


def quota(path, limit=None):
    value = Dqblk() if limit is None else Dqblk(hard=limit, valid=1)  # QIF_BLIMITS
    command = 0x800007 if limit is None else 0x800008  # Q_GETQUOTA / Q_SETQUOTA
    with directory_fd(path) as fd:
        # x86_64 __NR_quotactl_fd；QCMD(command, USRQUOTA)，不依赖 quota 工具或设备路径。
        if LIBC.syscall(443, fd, ctypes.c_uint32(command << 8), UID, ctypes.byref(value)) < 0:
            error = ctypes.get_errno()
            raise OSError(error, os.strerror(error), path)
    # 目录描述符指定来宾私有挂载；不通过设备名选择宿主卷。
    return value


def unprivileged_actor():
    guest_only(UID)
    assert os.getuid() == os.geteuid() == UID
    # 检查能力集合，而非仅凭 setpriv 命令或 UID 推断写入者的权限。
    caps = dict(line.split(':', 1) for line in Path('/proc/self/status').read_text().splitlines())
    assert all(int(caps[name], 16) == 0 for name in ('CapEff', 'CapPrm', 'CapBnd'))


def prove_edquot(path):
    # 写入直接走内核；不能等 Python 缓冲区关闭时才观察到错误。
    with (path / 'probe').open(mode='xb') as probe:
        try:
            written = os.write(probe.fileno(), b'q')
        except OSError as error:
            assert error.errno == errno.EDQUOT, error
        else:
            raise AssertionError('超出用户配额的写入未被内核拒绝', written)


def charge(path):
    unprivileged_actor()
    before = quota(path)
    assert before.hard == LIMIT_KIB and before.used == 0, (before.hard, before.used)
    (path / 'charge').write_bytes(bytes(LIMIT_KIB * 1024))
    prove_edquot(path)
    after = quota(path)
    free = os.statvfs(path)
    assert after.hard == LIMIT_KIB and after.used == LIMIT_KIB * 1024, (after.hard, after.used)
    # 若整卷也已写满，EDQUOT 探针无法独立证明是 UID 配额阻断。
    assert free.f_bavail > 8 and free.f_favail > 8, free
    print(f'UID={UID} caps=0 Q_GETQUOTA {before.used}→{after.used} B (hard {after.hard} KiB); '
          f'write EDQUOT={errno.EDQUOT}; statvfs 仍余 {free.f_bavail} 块和 {free.f_favail} inode', flush=True)


def exhaust(scratch, _mode):
    # 只有耗尽者能写入临时目录；额度必须记在随后恢复器使用的同一 UID。
    os.chown(scratch, UID, UID)
    subprocess.run([*ACTOR, sys.executable, '-IB', __file__, '--charge', scratch], check=True)


def require_isolated_boot():
    # 来宾标记和设备边界同时成立才允许配置 tmpfs 用户额度。
    cmdline = set(Path('/proc/cmdline').read_text().split())
    filesystems = {row.split(' - ', 1)[1].split()[0] for row in Path('/proc/self/mountinfo').read_text().splitlines()}
    if (not {'rdinit=/init', 'ssmt4.ac014_guest=1'} <= cmdline or set(os.listdir('/sys/class/net')) != {'lo'}
            or os.listdir('/sys/class/block') or not filesystems <= {'rootfs', 'ramfs', 'tmpfs', 'proc', 'sysfs', 'devtmpfs'}):
        raise SystemExit('拒绝运行：须由无网卡、块设备或共享挂载的一次性 initramfs 来宾显式启动')


def guest_only(uid):
    if not __debug__ or os.geteuid() != uid or os.uname().machine != 'x86_64':
        raise SystemExit(f'只允许在一次性 x86_64 来宾中以 UID {uid} 运行，并保持 Python 断言启用')
    require_isolated_boot()


@contextmanager
def target(home, binary):
    fixture = Fixture(home, binary, True)
    with ExitStack() as lifetime:
        # 即使叠加 quota 挂载失败，也必须回收 Fixture 先前的绑定挂载。
        lifetime.callback(unmount, fixture.games)
        chown_home(home)
        fixture.host = [*ACTOR, binary]
        lifetime.enter_context(tmpfs(fixture.games, OPTIONS))
        block = os.statvfs(fixture.games).f_frsize
        assert fixture.games.stat().st_dev != fixture.config.stat().st_dev and block == LIMIT_KIB * 1024
        quota(fixture.games, limit=LIMIT_KIB)
        yield fixture


def chown_home(home):
    for parent, _, files in os.walk(home):
        os.chown(parent, UID, UID)
        for name in files:
            os.chown(Path(parent) / name, UID, UID)


def main(binary):
    guest_only(0)
    # 临时 HOME 由来宾 root 创建，外层目录只需允许降权后的助手穿过。
    with TemporaryDirectory(prefix='ssmt4-ac014-', dir='/tmp') as work:
        root = Path(work)
        root.chmod(0o711)
        with target(root / 'early', binary) as fixture:
            mixed(fixture, 'blocks', exhaust=exhaust)
            print('early：apply 前已触限；queued、业务库未提交；释放后原计划回读并结算', flush=True)
        with target(root / 'late', binary) as fixture:
            error = mixed(fixture, 'late', exhaust=exhaust)
            assert 'os error 122' in error, error
            print('late：业务库提交后触限；Rust 返回 EDQUOT 122，publishing；释放后原计划回读并结算', flush=True)


if __name__ == '__main__':
    args = sys.argv[1:]
    if len(args) == 2 and args[0] == '--charge':
        charge(Path(args[1]))
    elif len(args) == 1:
        main(Path(args[0]).resolve(strict=True))
    else:
        raise SystemExit(__doc__)
