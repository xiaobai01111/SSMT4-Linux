"""Linux 系统调用入口屏障：只暂停测试子进程的一次真实操作，不改写参数或返回值。"""

from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, contextmanager
from functools import cache
from pathlib import Path
import ctypes as C
import errno
import os
import select
import socket
import subprocess
import sys


# Linux UAPI 的固定前缀；缓冲区本身由 libseccomp 按当前内核报告的大小分配。
class Call(C.Structure):
    _fields_ = [('id', C.c_uint64), ('tid', C.c_uint32), ('flags', C.c_uint32),
                ('nr', C.c_int32), ('arch', C.c_uint32), ('ip', C.c_uint64),
                ('args', C.c_uint64 * 6)]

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


class Reply(C.Structure):
    _fields_ = [('id', C.c_uint64), ('val', C.c_int64), ('error', C.c_int32), ('flags', C.c_uint32)]


@cache
def library():
    # 本机系统调用号交给系统库解析，不让测试依赖 x86_64 的编号或 ioctl 编码。
    api = C.CDLL('libseccomp.so.2', use_errno=True)
    api.seccomp_init.restype = C.c_void_p
    api.seccomp_release.restype = api.seccomp_notify_free.restype = None
    return api


def error_code(result):
    # libseccomp 遇到底层 ioctl 错误时可返回 ECANCELED，将实际错误留在 errno。
    return C.get_errno() if result == -errno.ECANCELED else -result


def checked(result):
    if result < 0:
        code = error_code(result)
        raise OSError(code, f'seccomp 通知屏障：{os.strerror(code)}')
    return result


def syscall_number(api, name):
    nr = api.seccomp_syscall_resolve_name(os.fsencode(name))
    if nr < 0:
        raise RuntimeError(f'本机不提供 {name} 系统调用')
    return nr


def exec_filtered(channel, name, argv):
    api = library()
    nr = syscall_number(api, name)
    context = C.c_void_p(api.seccomp_init(0x7fff0000))  # SCMP_ACT_ALLOW
    if not context:
        raise RuntimeError('无法创建 seccomp 过滤器')
    with ExitStack() as resources:
        resources.callback(api.seccomp_release, context)
        sender = resources.enter_context(socket.socket(fileno=int(channel)))
        checked(api.seccomp_rule_add(context, 0x7fc00000, nr, 0))  # SCMP_ACT_NOTIFY
        checked(api.seccomp_load(context))
        socket.send_fds(sender, [b'!'], [checked(api.seccomp_notify_fd(context))])
    # 直接 exec：Popen 的 PID 仍是真正的宿主/卸载 CLI；新工作线程自动继承通知规则。
    os.execvp(argv[0], argv)


@contextmanager
def buffers(api):
    request, reply = C.POINTER(Call)(), C.POINTER(Reply)()
    checked(api.seccomp_notify_alloc(C.byref(request), C.byref(reply)))
    with ExitStack() as resources:
        resources.callback(api.seccomp_notify_free, request, reply)
        yield request, reply


def current(result):
    # 信号可以撤回通知。仅重新等内核明确撤回或打断的通知，其余错误令测试失败。
    if error_code(result) in (errno.ENOENT, errno.EINTR):
        return False
    return checked(result) == 0


def stop_or_resume(listener, pair, matches):
    api = library()
    request, reply = pair
    C.memset(request, 0, C.sizeof(Call))
    if not current(api.seccomp_notify_receive(listener, request)):
        return False
    if matches(request.contents):
        # 不答复仍有效的命中；调用者检查现场后向真实进程发 SIGKILL。
        return current(api.seccomp_notify_id_valid(listener, C.c_uint64(request.contents.id)))
    reply.contents.id = request.contents.id
    reply.contents.flags = 1  # SECCOMP_USER_NOTIF_FLAG_CONTINUE，不模拟成功。
    current(api.seccomp_notify_respond(listener, reply))
    return False


def await_notification(events, listener):
    # 进程早退会使 pidfd 可读；监听端挂断也不是 syscall 命中。
    if events.poll() != [(listener, select.POLLIN)]:
        raise AssertionError('进程在选定的文件系统边界之前退出')


def watch(listener, pidfd, matches):
    api = library()
    events = select.poll()
    events.register(listener, select.POLLIN)
    events.register(pidfd, select.POLLIN)
    with buffers(api) as pair:
        await_notification(events, listener)
        while not stop_or_resume(listener, pair, matches):
            await_notification(events, listener)


@contextmanager
def filtered_process(name, launch):
    receiver, sender = socket.socketpair()

    def popen(argv, **options):
        wrapper = [sys.executable, '-I', '-B', __file__, str(sender.fileno()), name, *argv]
        return subprocess.Popen(wrapper, pass_fds=(sender.fileno(),), **options)

    with receiver, ExitStack() as processes:
        # 立即关闭父进程的发送端；启动器异常退出时接收端能看到 EOF，而非等自己持有的 FD。
        with sender:
            child = processes.enter_context(launch(popen))
        processes.callback(child.kill)
        yield child, receiver


def receive_listener(receiver):
    receiver.settimeout(10)
    handshake, fds, _, _ = socket.recv_fds(receiver, 1, 1)
    assert handshake == b'!' and len(fds) == 1, '无法安装 seccomp 通知屏障'
    return fds[0]


@contextmanager
def syscall_cut(name, matches, launch):
    """launch(popen) 按原参数启动；yield (Popen, wait)，wait() 只在命中指定调用时成功。"""
    with ExitStack() as lifetime:
        # 先杀进程，再等观察线程退出，最后关闭 FD；异常也不能留下持锁者或阻塞的 poll。
        files = lifetime.enter_context(ExitStack())
        worker = lifetime.enter_context(ThreadPoolExecutor(1))
        child, receiver = lifetime.enter_context(filtered_process(name, launch))
        listener = receive_listener(receiver)
        files.callback(os.close, listener)
        pidfd = os.pidfd_open(child.pid)
        files.callback(os.close, pidfd)
        # 就绪握手和 enqueue 也可能发出无关的同名调用，后台及时放行它们。
        hit = worker.submit(watch, listener, pidfd, matches)
        yield child, lambda: hit.result(timeout=20)


if __name__ == '__main__':
    exec_filtered(sys.argv[1], sys.argv[2], sys.argv[3:])
