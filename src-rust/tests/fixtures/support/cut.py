"""Linux 系统调用入口屏障：只暂停测试子进程的一次真实操作，不改写参数或返回值。"""

from contextlib import ExitStack, closing, contextmanager
from functools import partial
from multiprocessing import get_context
from pathlib import Path
import os
import socket
import subprocess
import sys

from . import trace


def observe(endpoints, boundary):
    unused, pipe = endpoints
    name, matches = boundary
    # pipe 与独立观察进程同寿命；退出时由内核关闭，父端据此区分握手和早退。
    try:
        # fork 保留匹配闭包；等待目标前关闭另一端，父进程退出时子进程能读到 EOF。
        with unused:
            number = trace.syscall_number(name)
        pid = int(pipe.recv_bytes())
        trace.watch(pid, (number, matches), pipe)
    except (AssertionError, OSError, RuntimeError) as error:
        # 启动与匹配错误走同一条私有通道，不依赖被测命令的 stderr。
        detail = f'{type(error).__name__}: {error}'.encode(errors='backslashreplace')
        pipe.send_bytes(detail)


def reap(process):
    # 先退出被测进程。若启动异常发生在发送 PID 前，观察者仍等待握手，需要单独回收。
    process.join(timeout=1)
    if process.is_alive():
        process.kill()
        process.join()


@contextmanager
def observer(name, matches):
    context = get_context('fork')
    parent, pipe = context.Pipe()
    process = context.Process(target=observe, args=((parent, pipe), (name, matches)))
    # 先于主命令创建观察进程，避免持有其 stdout；另一个进程不会抢走 Popen 的退出状态。
    with parent, closing(process), ExitStack() as lifetime:
        with pipe:
            process.start()
        lifetime.callback(reap, process)
        yield process.pid, parent


def spawn(authorization, argv, **options):
    sender, observer_pid = authorization
    # 包装器 exec 后保留 PID，但私有进程组的停点不会混入其他夹具的进程。
    wrapper = [sys.executable, '-I', '-B', trace.__file__, str(sender), str(observer_pid), *argv]
    return subprocess.Popen(wrapper, pass_fds=(sender,), start_new_session=True, **options)


def require_ack(message, failure):
    # 错误帧始终以诊断文字开头；只有成功帧可携带被拦截路径。
    if message.startswith(b'!'):
        return message[1:]
    detail = message.decode()
    raise RuntimeError(f'{failure}：{detail}' if detail else failure)


@contextmanager
def paused_process(launch, observer_pid):
    receiver, sender = socket.socketpair(type=socket.SOCK_SEQPACKET)

    with receiver, ExitStack() as lifetime:
        with sender:
            child = lifetime.enter_context(launch(partial(spawn, (sender.fileno(), observer_pid))))
        lifetime.callback(child.kill)
        receiver.settimeout(10)
        require_ack(receiver.recv(4096), '无法启动被观察进程')
        yield child, receiver


def receive(pipe, timeout):
    if not pipe.poll(timeout):
        raise TimeoutError('等待系统调用屏障超时')
    try:
        message = pipe.recv_bytes()
    except EOFError as error:
        raise RuntimeError('观察进程在确认系统调用屏障前退出') from error
    return require_ack(message, '系统调用屏障失败')


def selected_path(pipe):
    receipt = receive(pipe, 20)
    return Path(os.fsdecode(receipt)) if receipt else None


@contextmanager
def syscall_cut(name, matches, launch):
    """launch(popen) 启动子进程；wait() 命中后回传匹配函数选中的路径（如果有）。"""
    with observer(name, matches) as (pid, pipe), paused_process(launch, pid) as (child, control):
        # 父进程只在包装器授权观察者后发送此 PID，观察者不能选取其他进程。
        target = str(child.pid).encode()
        pipe.send_bytes(target)
        receive(pipe, 10)
        control.sendall(b'!')
        yield child, partial(selected_path, pipe)
