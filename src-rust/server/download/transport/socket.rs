//! 让连接、TLS 和 HTTP 共用同一可中断套接字；
//! 轮询间隔不是网络故障的判据。

use super::deadline::Deadline;
use rustix::{
    event::{PollFd, PollFlags, poll},
    net::{self, AddressFamily, SocketFlags, SocketType},
};
use std::{
    io::{self, Read, Write},
    net::{SocketAddr, TcpStream},
    time::Duration,
};
use ureq::{
    Error,
    unversioned::transport::{Buffers, ConnectionDetails, Connector, Either, LazyBuffers, NextTimeout, Transport},
};

/// 最多每 200 毫秒复查一次用户停止信号；网络就绪时 poll 会立即返回。
const CONTROL_INTERVAL: Duration = Duration::from_millis(200);

fn ready(fd: &mut PollFd<'_>, deadline: Deadline) -> Result<(), Error> {
    loop {
        let slice = deadline.remaining()?.min(CONTROL_INTERVAL);
        let timeout = rustix::event::Timespec { tv_sec: 0, tv_nsec: slice.subsec_nanos().into() };
        // 信号唤醒及切片用尽只代表需要重新检查任务状态，不应自动重发 HTTP 请求。
        match poll(std::slice::from_mut(fd), Some(&timeout)) {
            Ok(0) | Err(rustix::io::Errno::INTR) => continue,
            Ok(_) => return Ok(()),
            Err(error) => return Err(io::Error::from(error).into()),
        }
    }
}

/// 非阻塞建连沿用同一个内核 socket，慢链路不因检查取消而重新发送 SYN。
fn dial(addr: SocketAddr, deadline: Deadline) -> Result<TcpStream, Error> {
    let family = if addr.is_ipv4() { AddressFamily::INET } else { AddressFamily::INET6 };
    let flags = SocketFlags::NONBLOCK | SocketFlags::CLOEXEC;
    let fd = net::socket_with(family, SocketType::STREAM, flags, None).map_err(io::Error::from)?;
    let stream = TcpStream::from(fd);
    let started = net::connect(&stream, &addr);
    match started {
        Ok(()) => return Ok(stream),
        Err(rustix::io::Errno::INPROGRESS | rustix::io::Errno::INTR) => (),
        Err(error) => return Err(io::Error::from(error).into()),
    }
    // 可写也可能是连接失败；SO_ERROR 决定是否尝试下一个解析地址。
    ready(&mut PollFd::new(&stream, PollFlags::OUT), deadline)?;
    if let Some(error) = stream.take_error()? {
        return Err(error.into());
    }
    Ok(stream)
}

#[derive(Debug)]
pub(super) struct SocketConnector;

impl<In: Transport> Connector<In> for SocketConnector {
    type Out = Either<In, Socket>;

    fn connect<'a>(&self, details: &ConnectionDetails<'a>, input: Option<In>) -> Result<Option<Self::Out>, Error> {
        // HTTP CONNECT 已提供隧道时直接使用它，不再另外连接附件主机。
        if let Some(transport) = input {
            return Ok(Some(Either::A(transport)));
        }
        let stream = dial_first(details)?;
        Socket::new(stream, details).map(|socket| Some(Either::B(socket)))
    }
}

fn dial_first(details: &ConnectionDetails<'_>) -> Result<TcpStream, Error> {
    let deadline = Deadline::new(details.timeout)?;
    let mut last = Error::HostNotFound;
    // 没有地址时保留 DNS 错误；所有候选失败时报告最后一个实际诊断。
    for (index, addr) in details.addrs.iter().enumerate() {
        let share = deadline.share((details.addrs.len() - index) as u32)?;
        match dial(*addr, share) {
            Ok(stream) => return Ok(stream),
            Err(cause) => last = cause,
        }
    }
    Err(last)
}

#[derive(Debug)]
pub(super) struct Socket {
    stream: TcpStream,
    buffers: LazyBuffers,
}

impl Socket {
    /// 延迟创建 ureq 缓冲，只为真正连接成功的地址分配。
    fn new(stream: TcpStream, details: &ConnectionDetails<'_>) -> Result<Self, Error> {
        let config = details.config;
        stream.set_nodelay(config.no_delay())?;
        Ok(Self { stream, buffers: LazyBuffers::new(config.input_buffer_size(), config.output_buffer_size()) })
    }
}

/// 先尝试非阻塞 I/O，只有内核确实需要等待时才 poll；重试不会重发已写字节。
fn transfer<T>(mut fd: PollFd<'_>, deadline: Deadline, mut io: impl FnMut() -> io::Result<T>) -> Result<T, Error> {
    loop {
        deadline.remaining()?;
        match io() {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready(&mut fd, deadline)?,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => return Ok(result?),
        }
    }
}

impl Transport for Socket {
    fn buffers(&mut self) -> &mut dyn Buffers {
        &mut self.buffers
    }

    fn transmit_output(&mut self, amount: usize, timeout: NextTimeout) -> Result<(), Error> {
        let deadline = Deadline::new(timeout)?;
        // 内核可以只接受部分 TLS 记录；
        // 余下的数据与已发送前缀共用绝对截止时间。
        let mut bytes = &self.buffers.output()[..amount];
        while !bytes.is_empty() {
            let write = || (&self.stream).write(bytes);
            let n = transfer(PollFd::new(&self.stream, PollFlags::OUT), deadline, write)?;
            if n == 0 {
                return Err(io::Error::from(io::ErrorKind::WriteZero).into());
            }
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn await_input(&mut self, timeout: NextTimeout) -> Result<bool, Error> {
        let input = self.buffers.input_append_buf();
        // 只向缓冲区登记实际读取的字节；
        // 零表示对端已关闭，不是短暂不可读。
        let read = || (&self.stream).read(input);
        let n = transfer(PollFd::new(&self.stream, PollFlags::IN), Deadline::new(timeout)?, read)?;
        self.buffers.input_appended(n);
        Ok(n != 0)
    }

    // 池中空闲连接若收到额外数据、EOF 或错误，不能继续作为新请求的连接。
    fn is_open(&mut self) -> bool {
        matches!(self.stream.peek(&mut [0]), Err(e) if e.kind() == io::ErrorKind::WouldBlock)
    }
}
