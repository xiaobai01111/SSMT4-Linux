"""只跟踪夹具启动并明确授权的进程，不变更系统策略或伪造系统调用结果。"""

from functools import cache
from pathlib import Path
import ctypes as C
import os
import signal
import socket
import sys


# PTRACE_GET_SYSCALL_INFO 的 Linux UAPI 前缀及入口参数，不读取架构专用寄存器。
class Call(C.Structure):
    _fields_ = [('kind', C.c_uint8), ('_pad', C.c_uint8 * 3), ('arch', C.c_uint32),
                ('ip', C.c_uint64), ('sp', C.c_uint64), ('nr', C.c_uint64), ('args', C.c_uint64 * 6)]

    def fd_path(self, index):
        fd = C.c_int(self.args[index]).value
        entry = 'cwd' if fd == -100 else f'fd/{fd}'  # AT_FDCWD
        return Path(os.readlink(f'/proc/{self.tid}/{entry}'))

    def path_at(self, directory, name):
        # 只读本测试所启动的子进程。路径在发起调用的线程中读取，别用观察者自己的 FD 表。
        with open(f'/proc/{self.tid}/mem', 'rb', buffering=0) as memory:
            raw = os.pread(memory.fileno(), 4096, self.args[name])
        path, end, _ = raw.partition(b'\0')
        assert end, '系统调用路径不是有效的 Linux 路径'
        path = Path(os.fsdecode(path))
        return path if path.is_absolute() else self.fd_path(directory) / path


CONT, SYSCALL = 7, 24
SEIZE, INTERRUPT, GET_SYSCALL_INFO = 0x4206, 0x4207, 0x420e
WAIT_ALL = 0x40000000
SYSCALL_STOP = signal.SIGTRAP | 0x80
# 区分系统调用与信号，跟踪 fork/clone/exec；观察进程异常结束时由内核回收被跟踪者。
TRACE_OPTIONS = 0x1f | (1 << 20)


@cache
def libc():
    api = C.CDLL(None, use_errno=True)
    api.ptrace.argtypes = (C.c_uint, C.c_int, C.c_void_p, C.c_void_p)
    api.ptrace.restype = C.c_long
    return api


def trace(operation, pid, operands=(0, 0)):
    result = libc().ptrace(operation, pid, *operands)
    if result < 0:
        code = C.get_errno()
        raise OSError(code, f'ptrace {operation:#x} ({pid})：{os.strerror(code)}')


def syscall_number(name):
    # libseccomp 只解析本机系统调用号，不向已有 seccomp 过滤树添加监听器。
    nr = C.CDLL('libseccomp.so.2').seccomp_syscall_resolve_name(os.fsencode(name))
    if nr < 0:
        raise RuntimeError(f'本机不提供 {name} 系统调用')
    return nr


def enter_trace(pid):
    # 目标此时在等握手；绑定成功后再允许它 exec 正式二进制，不会错过早期文件操作。
    trace(SEIZE, pid, (0, TRACE_OPTIONS))
    trace(INTERRUPT, pid)
    assert os.WIFSTOPPED(os.waitpid(pid, WAIT_ALL)[1]), '子进程在设置边界前退出'
    trace(SYSCALL, pid)


def stops(pid):
    # 被测命令有私有进程组；只等待属于本次试验的进程和线程。
    while True:
        event = os.waitpid(-pid, WAIT_ALL)
        tid, status = event
        if os.WIFSTOPPED(status):
            yield event
        elif tid == pid:
            return


def matched_call(stop, query, boundary):
    tid, status = stop
    if os.WSTOPSIG(status) != SYSCALL_STOP:
        return False
    call, operands = query
    trace(GET_SYSCALL_INFO, tid, operands)
    number, matches = boundary
    call.tid = tid
    return call.kind == 1 and call.nr == number and matches(call)  # PTRACE_SYSCALL_INFO_ENTRY


def resume(stop, mode):
    tid, status = stop
    signum = os.WSTOPSIG(status)
    # 只转交真实信号；ptrace 合成的事件不能改变测试命令的行为。
    delivery = 0 if status >> 16 or signum == SYSCALL_STOP else signum
    try:
        trace(mode, tid, (0, delivery))
    except ProcessLookupError:
        # 父测试可能刚发 SIGKILL；继续收取进程组的退出事件。
        pass


def hold_entry(events, boundary):
    # 每个 syscall 停点复用同一块缓冲区，只在命中编号后读取目标进程的路径。
    call = Call()
    query = call, (C.sizeof(call), C.byref(call))
    for stop in events:
        selected = matched_call(stop, query, boundary)
        if selected:
            return selected
        resume(stop, SYSCALL)
    raise AssertionError('进程在选定的文件系统边界之前退出')


def watch(pid, boundary, pipe):
    enter_trace(pid)
    # 启动和命中是有序帧，前者允许 exec，后者才允许断言现场。
    pipe.send_bytes(b'!')
    events = stops(pid)
    selected = hold_entry(events, boundary)
    # 需要在父进程复核目录身份时，随命中回执原样传回路径的文件系统字节。
    receipt = os.fsencode(selected) if isinstance(selected, Path) else b''
    pipe.send_bytes(b'!' + receipt)
    # 命中的线程留在真实入口，其他线程继续服务 IPC，直到测试强杀。
    for stop in events:
        resume(stop, CONT)


def exec_traced(channel, observer_pid, argv):
    with socket.socket(fileno=int(channel)) as control:
        # 只授权本次夹具创建的观察者访问本进程，不改变系统 ptrace 或 seccomp 策略。
        if libc().prctl(0x59616d61, int(observer_pid), 0, 0, 0) < 0:  # PR_SET_PTRACER
            code = C.get_errno()
            detail = os.strerror(code).encode()
            control.sendall(detail)
            raise OSError(code, '无法授权观察进程')
        control.sendall(b'!')
        assert control.recv(1) == b'!', '观察进程未就绪'
    os.execvp(argv[0], argv)


if __name__ == '__main__':
    exec_traced(sys.argv[1], sys.argv[2], sys.argv[3:])
