//! 持续排空子进程的输出，收到停止信号时只读取内核中已经排队的字节。

use rustix::{
    event::{PollFd, PollFlags, poll},
    io::{ioctl_fionread, retry_on_intr},
};
use std::io::{self, PipeReader, Read};

// stop 的写端只有监督线程持有；
// 关闭时 POLLHUP 同样可读，空闲期间无需定时轮询。
pub(crate) fn stopping(pipe: &impl std::os::fd::AsFd, stop: &PipeReader) -> io::Result<bool> {
    let mut fds = [PollFd::new(pipe, PollFlags::IN), PollFd::new(stop, PollFlags::IN)];
    retry_on_intr(|| poll(&mut fds, None))?;
    Ok(!fds[1].revents().is_empty())
}

fn receive(reader: &mut impl Read, buf: &mut [u8], collect: &mut impl FnMut(&[u8])) -> io::Result<usize> {
    let n = loop {
        let received = reader.read(buf);
        match received {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => break result?,
        }
    };
    if n != 0 {
        collect(&buf[..n]);
    }
    Ok(n)
}

// 主进程退出不等于最后一个继承写端已关闭。
// 只读出当时已经排队的字节，不等后代或 EOF。
pub(crate) fn drain(mut pipe: PipeReader, stop: PipeReader, mut collect: impl FnMut(&[u8])) -> io::Result<()> {
    let mut buf = [0; 16 * 1024];
    while !stopping(&pipe, &stop)? {
        if receive(&mut pipe, &mut buf, &mut collect)? == 0 {
            return Ok(());
        }
    }
    let count = ioctl_fionread(&pipe)?;
    let mut tail = pipe.take(count);
    while receive(&mut tail, &mut buf, &mut collect)? != 0 {}
    Ok(())
}
