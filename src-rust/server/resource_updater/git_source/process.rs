//! 从 Git 管道按字节与时间预算读取，任何退出路径都会回收子进程。

use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::Errno,
    process::{Resource, getrlimit, setrlimit},
};
use std::{
    io::{self, Read},
    os::unix::process::{CommandExt, ExitStatusExt},
    process::{Child, ChildStdout, Command, ExitStatus, Stdio},
    thread,
    time::{Duration, Instant},
};

// Git 解析本地对象时独立分配内存，限制不只适用于应用读取的输出。
const GIT_MEMORY_LIMIT: u64 = 512 * 1024 * 1024;

/// 元数据和完整文件必须读到 EOF，只有探测模式可在第三行后结束。
pub(super) enum ReadMode {
    Header(usize),
    Whole(usize),
}

impl ReadMode {
    fn bounds(self) -> (usize, Option<usize>) {
        // Header 模式同时精确计数换行符，短文件读到 EOF 即结束。
        match self {
            Self::Header(limit) => (limit, Some(3)),
            Self::Whole(limit) => (limit, None),
        }
    }
}

/// 从启动到退出仅由一个所有者负责等待和回收。
struct Running(Child);

impl Running {
    fn start(command: &mut Command) -> io::Result<Self> {
        // 调用进程可能已设置更严格的限制，子进程只收紧软限制。
        let mut limit = getrlimit(Resource::As);
        limit.current = Some(limit.current.unwrap_or(GIT_MEMORY_LIMIT).min(GIT_MEMORY_LIMIT));
        // SAFETY: 子进程只调用 setrlimit 系统接口，不操作父进程的内存或锁。
        unsafe { command.pre_exec(move || setrlimit(Resource::As, limit).map_err(Into::into)) };
        command.stdin(Stdio::null()).stdout(Stdio::piped()).spawn().map(Self)
    }

    fn wait(&mut self, deadline: Instant) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.0.try_wait()? {
                return Ok(status);
            }
            // 管道结束与 Git 退出有时间差，等待也计入同一预算。
            thread::sleep(time_remaining(deadline)?.min(Duration::from_millis(5)));
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        // 任何读取或等待失败的路径都必须终止并回收子进程。
        if !matches!(self.0.try_wait(), Ok(Some(_))) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

pub(super) fn capture(command: &mut Command, mode: ReadMode, timeout: Duration) -> io::Result<Vec<u8>> {
    let deadline = Instant::now() + timeout;
    super::stderr::with_summary(command, |cmd| capture_stdout(cmd, mode, deadline))
}

fn capture_stdout(command: &mut Command, mode: ReadMode, deadline: Instant) -> io::Result<Vec<u8>> {
    let mut running = Running::start(command)?;
    let pipe = running.0.stdout.take().ok_or_else(|| io::Error::other("缺少 Git 输出管道"))?;
    // 读端移入读取函数，正常返回或失败时都会先关闭再回收。
    let (output, prefix_only) = read_output(pipe, mode, deadline)?;
    let status = running.wait(deadline)?;
    // 只在收到三行并主动关闭管道后，才接受预期的 SIGPIPE。
    if status.success() || (prefix_only && status.signal() == Some(libc::SIGPIPE)) {
        return Ok(output);
    }
    Err(io::Error::other(format!("Git 命令执行失败 ({status})")))
}

fn read_output(mut pipe: ChildStdout, mode: ReadMode, deadline: Instant) -> io::Result<(Vec<u8>, bool)> {
    let (limit, mut lines) = mode.bounds();
    let mut output = Vec::new();
    let mut block = [0; 8192];
    loop {
        wait_for_output(&pipe, deadline)?;
        // 多读一个字节区分恰好达上限与溢出，超限字节不会进入结果。
        // 管道没有按行读取的系统调用。头部逐字节取到第三个换行，小文件也不会预读正文。
        let chunk = if lines.is_some() { 1 } else { block.len() };
        let budget = (limit + 1 - output.len()).min(chunk);
        let count = pipe.read(&mut block[..budget])?;
        if count == 0 {
            return Ok((output, false));
        }
        let end = lines.as_mut().and_then(|lines| header_end(&block[..count], lines));
        // 早停位置可能落在当前块中间，后三行之外的字节不交给解析器。
        let data = &block[..end.unwrap_or(count)];
        if output.len() + data.len() > limit {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Git 输出超过字节上限"));
        }
        output.extend_from_slice(data);
        if end.is_some() {
            return Ok((output, true));
        }
    }
}

// 跨块保留剩余行数，第三个换行符计入返回值。
fn header_end(bytes: &[u8], lines: &mut usize) -> Option<usize> {
    bytes
        .iter()
        .position(|byte| {
            *lines -= usize::from(*byte == b'\n');
            *lines == 0
        })
        .map(|position| position + 1)
}

fn wait_for_output(pipe: &ChildStdout, deadline: Instant) -> io::Result<()> {
    let mut fds = [PollFd::new(pipe, PollFlags::IN)];
    loop {
        // 管道只有此处读取。进程退出时 poll 的 HUP 也会唤醒读取，使其观察到 EOF。
        let timeout = Timespec::try_from(time_remaining(deadline)?).map_err(|_| io::Error::other("Git 等待时间无效"))?;
        match poll(&mut fds, Some(&timeout)) {
            Ok(0) => return Err(timed_out()),
            Ok(_) => return Ok(()),
            // 收到信号后重新计算剩余预算，避免推迟超时。
            Err(Errno::INTR) => continue,
            Err(error) => return Err(error.into()),
        }
    }
}

fn time_remaining(deadline: Instant) -> io::Result<Duration> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() { Err(timed_out()) } else { Ok(remaining) }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "Git 读取超时")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Write, pipe},
        os::fd::OwnedFd,
    };

    #[test]
    fn third_line_leaves_the_body_unread_in_the_pipe() -> io::Result<()> {
        let (reader, mut writer) = pipe()?;
        let mut remaining = reader.try_clone()?;
        writer.write_all(b"version=1\n# two\n# three\nbody")?;
        drop(writer);
        // 两个读句柄共享管道。检查剩余字节可以区分真正早停与读完整文件后截断。
        let stdout = ChildStdout::from(OwnedFd::from(reader));
        let deadline = Instant::now() + Duration::from_secs(1);
        let (header, stopped) = read_output(stdout, ReadMode::Header(4096), deadline)?;
        assert!(stopped);
        assert_eq!(header, b"version=1\n# two\n# three\n");
        let mut body = Vec::new();
        remaining.read_to_end(&mut body)?;
        assert_eq!(body, b"body");
        Ok(())
    }
}
