//! 桌面宿主接管子进程的两个标准流，私有 IPC 和开发端口通知仍各走原通道。

mod diagnostic;
mod lines;

use lines::Lines;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use ssmt4_linux::logging::Logger;
use std::io::{self, PipeReader, Read};
use std::process::Command;
use std::thread;

#[derive(Clone, Copy)]
pub(super) struct ChildOutput<'a> {
    module: &'static str,
    logger: &'a Logger,
}

impl<'a> ChildOutput<'a> {
    pub(super) fn new(module: &'static str, logger: &'a Logger) -> Self {
        Self { module, logger }
    }

    pub(super) fn capture(self, mut command: Command, supervise: impl FnOnce(Command) -> io::Result<()>) -> io::Result<()> {
        let (out, child_out) = io::pipe()?;
        let (err, child_err) = io::pipe()?;
        let (stop, signal) = io::pipe()?;
        // 向 Node 提供真正的 pipe，CLI 会选择非交互输出，Chromium 可直接使用原生写调用。
        command.stdout(child_out).stderr(child_err).env("NO_COLOR", "1").env_remove("FORCE_COLOR");
        thread::scope(|scope| {
            // 未标出等级的行保持未分类；stdout/stderr 只是采集通道，不是严重度。
            let stdout = scope.spawn(|| read_stream(out, &stop, Lines::new(self, "stdout")));
            let stderr = scope.spawn(|| read_stream(err, &stop, Lines::new(self, "stderr")));
            let status = supervise(command);
            // 后代可能继承输出管道。独立停止信号同时唤醒两个正在等待数据的读端。
            drop(signal);
            let stdout = join(stdout);
            let stderr = join(stderr);
            // 先报告实际的启动或退出错误。两个读端在此之前均已回收。
            status.and(stdout).and(stderr)
        })
    }
}

fn join(reader: thread::ScopedJoinHandle<'_, io::Result<()>>) -> io::Result<()> {
    reader.join().map_err(|_| io::Error::other("子进程日志接收线程意外退出"))?
}

fn read_stream(mut pipe: PipeReader, stop: &PipeReader, mut lines: Lines<'_>) -> io::Result<()> {
    let mut buffer = [0; 8192];
    while wait_for_data(&pipe, stop, &mut lines)? {
        let n = rustix::io::retry_on_intr(|| rustix::io::read(&pipe, &mut buffer[..]))?;
        if n == 0 {
            break;
        }
        lines.collect(&buffer[..n]);
    }
    // 崩溃时最后一行可能没有换行符，已收到的诊断仍然有效。
    lines.collect(&queued_bytes(&mut pipe)?);
    lines.finish();
    Ok(())
}

fn queued_bytes(pipe: &mut PipeReader) -> io::Result<Vec<u8>> {
    // 独占读端，只取退出时已排队的精确字节数。继承写端的后代不会延长会话。
    let count = rustix::io::ioctl_fionread(&*pipe)?;
    let mut tail = vec![0; count as usize];
    pipe.read_exact(&mut tail)?;
    Ok(tail)
}

fn wait_for_data(stream: &PipeReader, stop: &PipeReader, lines: &mut Lines<'_>) -> io::Result<bool> {
    // 分块到达的堆栈可并回同一条诊断。没有待发事件时完全阻塞，避免空闲轮询。
    let grace = Timespec { tv_sec: 0, tv_nsec: 80_000_000 };
    let mut fds = [PollFd::new(stream, PollFlags::IN), PollFd::new(stop, PollFlags::IN)];
    loop {
        let timeout = lines.pending().then_some(&grace);
        let count = rustix::io::retry_on_intr(|| poll(&mut fds, timeout))?;
        // 两端同时就绪时优先收尾，排队的标准流字节由 queued_bytes 读取。
        if count > 0 {
            return Ok(fds[1].revents().is_empty());
        }
        lines.flush();
    }
}
