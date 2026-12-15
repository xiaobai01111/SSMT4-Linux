//! 排空管道与读取进程退出状态并行，主命令退出后只为已在途的字节保留短暂等待。
use super::*;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    io::retry_on_intr,
};
use std::{
    io::{PipeReader, Read},
    os::fd::OwnedFd,
    process::{Child, ExitStatus},
};

struct Pipes {
    streams: [Option<PipeReader>; 2],
    eof: [bool; 2],
    prefix: Vec<u8>,
}

// 所有权一次性转交给 PipeReader，不再由 Child 同时关闭。
fn pipe<T: Into<OwnedFd>>(source: T) -> PipeReader {
    PipeReader::from(source.into())
}

impl Pipes {
    fn new(child: &mut Child) -> Self {
        Self { streams: [child.stdout.take().map(pipe), child.stderr.take().map(pipe)], eof: [false; 2], prefix: Vec::new() }
    }

    fn receive(&mut self, index: usize, capture: &mut Option<Capture>) {
        // 每次就绪只处理一个固定大小的块，避免连续 stdout 饿死 stderr。
        let mut buf = [0; 16384];
        let result = self.streams[index].as_mut().unwrap().read(&mut buf);
        match result {
            Ok(0) => {
                self.eof[index] = true;
                self.streams[index] = None;
            }
            Ok(n) => self.collect(index, &buf[..n], capture),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => (),
            Err(_) => self.streams[index] = None,
        }
    }

    fn collect(&mut self, index: usize, bytes: &[u8], capture: &mut Option<Capture>) {
        // 只用标准错误的前 4 KiB 推断固定原因，任何程序输出都不是监督协议。
        if index == 1 {
            self.prefix.extend_from_slice(&bytes[..bytes.len().min(4096 - self.prefix.len())]);
        }
        if let Some(capture) = capture {
            capture.append(index, bytes);
        }
    }

    fn ready(&self) -> io::Result<[bool; 2]> {
        // 只为尚未到达 EOF 的通道注册轮询，保持原有流索引。
        let mut polls: Vec<_> = self.streams.iter().flatten().map(|stream| PollFd::new(stream, PollFlags::IN)).collect();
        // 短超时使仅写文件、未写任一管道的游戏也会推进采集。
        let timeout = Timespec { tv_sec: 0, tv_nsec: 20_000_000 };
        retry_on_intr(|| poll(&mut polls, Some(&timeout)))?;
        let mut flags = polls.iter().map(|fd| !fd.revents().is_empty());
        Ok(self.streams.each_ref().map(|stream| stream.is_some() && flags.next().unwrap_or_default()))
    }

    fn observe(&mut self, child: &mut Child, capture: &mut Option<Capture>) -> io::Result<ExitStatus> {
        // 第一次观察到进程退出才启动宽限期，不随继承者的新输出延长。
        let mut exit = None;
        loop {
            if let Some((status, time)) = exit
                && self.done(time)
            {
                return Ok(status);
            }
            if exit.is_none() {
                exit = child.try_wait()?.map(|status| (status, Instant::now()));
            }
            // 日志文件可能在两次管道读取之间更新；长时间安静的游戏也需要采样。
            self.pump(capture, child.id())?;
        }
    }

    fn pump(&mut self, capture: &mut Option<Capture>, pid: u32) -> io::Result<()> {
        for (i, ready) in self.ready()?.into_iter().enumerate() {
            if ready {
                self.receive(i, capture)
            }
        }
        if let Some(capture) = capture {
            capture.tick(pid);
        }
        Ok(())
    }

    fn done(&self, since: Instant) -> bool {
        if self.streams.iter().all(Option::is_none) {
            return true;
        }
        if since.elapsed() < Duration::from_millis(50) {
            return false;
        }
        // 字节解析本身可能超过 50ms。已关闭的写端不会继续增长，必须排空缓冲直至 EOF。
        self.streams.iter().flatten().all(|stream| {
            let mut fds = [PollFd::new(stream, PollFlags::IN)];
            let _ = retry_on_intr(|| poll(&mut fds, Some(&Timespec::default())));
            !fds[0].revents().contains(PollFlags::HUP)
        })
    }
}

pub(super) fn wait(mut child: Child, mut capture: Option<Capture>) -> io::Result<Outcome> {
    let mut pipes = Pipes::new(&mut child);
    let status = pipes.observe(&mut child, &mut capture).or_else(|_| {
        // 采集失败也必须回收子进程；不允许悬挂的读端堵住游戏。
        pipes.streams = [None, None];
        child.wait()
    })?;
    // 原始前缀留在监督器内，只有已识别的错误类别可以返回上游。
    let mut outcome = Outcome::new(status, &pipes.prefix);
    if let Some(capture) = capture {
        capture.finish(&mut outcome, status, pipes.eof);
    }
    Ok(outcome)
}
