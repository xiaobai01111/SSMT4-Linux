//! 单次业务连接转交有界输入、分路输出和原生退出状态。
//! 普通助手随连接结束回收；游戏脱离窗口，但仍由自己的助手持有业务租约。

use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::{
    fs::File,
    io::{self, PipeReader, PipeWriter, Read, Write},
    os::{
        fd::{AsFd, AsRawFd, FromRawFd},
        unix::{
            net::UnixStream,
            process::{CommandExt, ExitStatusExt},
        },
    },
    process::{Child, Command, ExitStatus, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

use super::{GAME_EVENTS, invalid};

pub(super) const POLL: Timespec = Timespec { tv_sec: 0, tv_nsec: 50_000_000 };
const PACKET: usize = 8192;
// 帧头不能跨越内容缓冲区；空输出用 EOF 表示，不发送零长数据帧。
const STATUS: u8 = 0;
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const EVENTS: u8 = 3;
pub(super) fn receive(mut stream: UnixStream, mut events: Option<File>, mut checking: bool) -> io::Result<ExitStatus> {
    let mut out = io::stdout().lock();
    let mut err = io::stderr().lock();
    // 标准输出和错误流各持同一把锁直到最后一帧，不能相互拼接。
    let mut buffer = [0; PACKET];
    loop {
        let (tag, payload) = read_frame(&mut stream, &mut buffer)?;
        match tag {
            STATUS => return decode_status(payload),
            STDOUT => {
                out.write_all(payload)?;
                out.flush()?;
                checking = relay_permit(&mut stream, payload, checking)?;
            }
            STDERR => err.write_all(payload)?,
            EVENTS => events.as_mut().ok_or_else(invalid)?.write_all(payload)?,
            _ => return Err(invalid()),
        }
    }
}

fn read_frame<'a>(stream: &mut UnixStream, buffer: &'a mut [u8; PACKET]) -> io::Result<(u8, &'a mut [u8])> {
    let mut header = [0; 3];
    stream.read_exact(&mut header)?;
    let size = u16::from_be_bytes([header[1], header[2]]) as usize;
    // 拒绝空帧或过长帧，不为不可信的长度另行分配内存。
    let payload = buffer.get_mut(..size).filter(|data| !data.is_empty()).ok_or_else(invalid)?;
    stream.read_exact(payload)?;
    Ok((header[0], payload))
}

fn decode_status(payload: &[u8]) -> io::Result<ExitStatus> {
    // 转交原始 wait 字段，窗口仍可区分退出码和信号。
    let raw = i32::from_be_bytes(payload.try_into().map_err(|_| invalid())?);
    Ok(ExitStatus::from_raw(raw))
}

fn relay_permit(stream: &mut UnixStream, payload: &[u8], checking: bool) -> io::Result<bool> {
    if !checking || !matches!(payload, b"." | b"?") {
        return Ok(false);
    }
    // 只转交每个检查点的一字节许可。窗口关闭表示停止，不发送通用 stdin。
    let mut permit = [0];
    let granted = io::stdin().read(&mut permit)? == 1 && permit == *b"1";
    stream.write_all(if granted { b"1" } else { b"0" })?;
    // 最后一次许可之后的 stdout 是结果，不再用它触发输入。
    Ok(granted && payload == b".")
}

pub(super) fn window_events() -> io::Result<File> {
    // 可选流只取自客户端自己的标准约定位置，绝不向宿主发送文件描述符。
    let fd = unsafe { libc::fcntl(3, libc::F_DUPFD_CLOEXEC, 4) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

pub(super) enum Input<'a> {
    Bytes(&'a [u8]),
    Check,
}

pub(super) fn run(
    (mut command, input): (Command, Input<'_>),
    (mut stream, stop): (UnixStream, &AtomicBool),
    (game, events): (bool, bool),
) -> io::Result<()> {
    // 旧窗口的排队请求在运行前就必须放弃，不产生短命子进程。
    if stop.load(Ordering::Acquire) || disconnected(&stream)? {
        return Ok(());
    }
    let (mut feed, child_in) = Feed::attach(&stream, input)?;
    let (stdout, child_out) = io::pipe()?;
    let (stderr, child_err) = io::pipe()?;
    let (mut event_out, event_in) = event_channel(&mut command, events)?;
    if game {
        configure_game(&mut command, event_in);
    } else {
        command.process_group(0);
        ssmt4_linux::stop_with_parent(&mut command);
    }
    let mut child = Running { child: Some(command.stdin(child_in).stdout(child_out).stderr(child_err).spawn()?), game };
    drop(command); // 先关闭宿主保留的写端，再等待 EOF。
    // 标准输出管道在回收子进程前释放；套接字及游戏事件端留到回收结束。
    Relay {
        stream: &mut stream,
        feed: &mut feed,
        stdout: Some(stdout),
        stderr: Some(stderr),
        events: &mut event_out,
        packet: [0; PACKET + 3],
    }
    .pump(&mut child, stop)
}

fn event_channel(command: &mut Command, events: bool) -> io::Result<(Option<UnixStream>, Option<std::os::fd::OwnedFd>)> {
    if !events {
        return Ok((None, None));
    }
    let (reader, writer) = UnixStream::pair()?;
    // 源描述符不能等于 3，确保 dup2 清除目标的 CLOEXEC 标志。
    let writer = rustix::io::fcntl_dupfd_cloexec(&writer, 4)?;
    command.env(GAME_EVENTS, "3");
    Ok((Some(reader), Some(writer)))
}

fn configure_game(command: &mut Command, event_in: Option<std::os::fd::OwnedFd>) {
    // 游戏不属于窗口或宿主进程组，关窗后继续持有租约。
    // SAFETY: 子进程在 exec 前只调用 setsid 和 dup2，所需描述符由闭包持有。
    unsafe { command.pre_exec(move || begin_game_session(event_in.as_ref())) };
}

fn begin_game_session(event_in: Option<&std::os::fd::OwnedFd>) -> io::Result<()> {
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    // 不请求游戏事件时不动描述符 3，其他标准流继续使用原有管道。
    let Some(fd) = event_in else { return Ok(()) };
    if unsafe { libc::dup2(fd.as_raw_fd(), 3) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

struct Feed<'a> {
    writer: Option<PipeWriter>,
    rest: &'a [u8],
    checking: bool,
}

impl<'a> Feed<'a> {
    fn attach(stream: &UnixStream, input: Input<'a>) -> io::Result<(Self, Stdio)> {
        let checking = matches!(input, Input::Check);
        let (writer, child, rest) = match input {
            Input::Check => {
                // 互动助手只在许可处使用 stdin；监督者只观察该连接的断开。
                stream.set_read_timeout(Some(super::UPLOAD))?;
                let channel: std::os::fd::OwnedFd = stream.try_clone()?.into();
                (None, Stdio::from(channel), &[][..])
            }
            Input::Bytes([]) => (None, Stdio::null(), &[][..]),
            Input::Bytes(bytes) => {
                let (reader, writer) = io::pipe()?;
                (Some(writer), Stdio::from(reader), bytes)
            }
        };
        Ok((Self { writer, rest, checking }, child))
    }

    fn write_ready(&mut self) -> io::Result<()> {
        let Some(pipe) = &mut self.writer else { return Ok(()) };
        // 管道只有一个写者；POLLOUT 后写入最多 PIPE_BUF 字节不会阻塞。
        let written = pipe.write(&self.rest[..self.rest.len().min(4096)]);
        match written {
            Ok(n) => self.rest = &self.rest[n..],
            Err(error) if error.kind() == io::ErrorKind::BrokenPipe => self.rest = &[],
            Err(error) => return Err(error),
        }
        if self.rest.is_empty() {
            // 即便助手主动关闭读端，也应继续转交已产生的结果和退出状态。
            self.writer = None;
        }
        Ok(())
    }
}

struct Relay<'a, 'input> {
    stream: &'a mut UnixStream,
    feed: &'a mut Feed<'input>,
    stdout: Option<PipeReader>,
    stderr: Option<PipeReader>,
    events: &'a mut Option<UnixStream>,
    packet: [u8; PACKET + 3],
}

impl Relay<'_, '_> {
    fn pump(&mut self, child: &mut Running, stop: &AtomicBool) -> io::Result<()> {
        while !stop.load(Ordering::Acquire) {
            let [peer, supply, out, err, events] = self.ready()?;
            // 单次连接只能发送一个请求；断线或额外数据均结束请求。
            if peer || stop.load(Ordering::Acquire) {
                return Ok(());
            }
            if supply {
                self.feed.write_ready()?;
            }
            self.forward_outputs([out, err, events])?;
            // 先读完所有通道，再发送退出状态；不能因子进程已退出就丢弃尾帧。
            if self.drained()
                && let Some(status) = child.try_wait()?
            {
                let [a, b, c, d] = status.into_raw().to_be_bytes();
                return self.stream.write_all(&[STATUS, 0, 4, a, b, c, d]);
            }
        }
        Ok(())
    }

    fn ready(&self) -> io::Result<[bool; 5]> {
        let stream = &*self.stream;
        let mut fds = [
            PollFd::new(stream, if self.feed.checking { PollFlags::empty() } else { PollFlags::IN }),
            poll_fd(self.feed.writer.as_ref(), stream, PollFlags::OUT),
            poll_fd(self.stdout.as_ref(), stream, PollFlags::IN),
            poll_fd(self.stderr.as_ref(), stream, PollFlags::IN),
            poll_fd(self.events.as_ref(), stream, PollFlags::IN),
        ];
        rustix::io::retry_on_intr(|| poll(&mut fds, Some(&POLL)))?;
        // 错误和挂起也唤醒对应方向，由实际读写区分 EOF 与失败。
        Ok(fds.map(|fd| !fd.revents().is_empty()))
    }

    fn forward_outputs(&mut self, [out, err, events]: [bool; 3]) -> io::Result<()> {
        if out {
            emit(&mut self.stdout, STDOUT, (self.stream, &mut self.packet))?;
        }
        if err {
            emit(&mut self.stderr, STDERR, (self.stream, &mut self.packet))?;
        }
        if events {
            emit(self.events, EVENTS, (self.stream, &mut self.packet))?;
        }
        Ok(())
    }

    fn drained(&self) -> bool {
        self.stdout.is_none() && self.stderr.is_none() && self.events.is_none()
    }
}

fn disconnected(stream: &UnixStream) -> io::Result<bool> {
    let mut fds = [PollFd::new(stream, PollFlags::IN)];
    let now = Timespec { tv_sec: 0, tv_nsec: 0 };
    Ok(rustix::io::retry_on_intr(|| poll(&mut fds, Some(&now)))? != 0)
}

fn poll_fd<'a>(fd: Option<&'a impl AsFd>, fallback: &'a UnixStream, flags: PollFlags) -> PollFd<'a> {
    // 停用的流不能误读主套接字；留空的事件标志只保留相同的轮询布局。
    match fd {
        Some(fd) => PollFd::new(fd, flags),
        None => PollFd::new(fallback, PollFlags::empty()),
    }
}

fn emit(source: &mut Option<impl Read>, tag: u8, (stream, packet): (&mut UnixStream, &mut [u8; PACKET + 3])) -> io::Result<()> {
    let Some(reader) = source else { return Ok(()) };
    // 将正文直接读入帧缓冲区，错误流和事件流不需要额外复制。
    let n = reader.read(&mut packet[3..])?;
    if n == 0 {
        *source = None;
        return Ok(());
    }
    let [high, low] = (n as u16).to_be_bytes();
    packet[..3].copy_from_slice(&[tag, high, low]);
    stream.write_all(&packet[..n + 3])
}

struct Running {
    child: Option<Child>,
    game: bool,
}

impl Running {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        let status = self.child.as_mut().expect("native operation child").try_wait()?;
        if status.is_some() {
            self.child = None;
        }
        Ok(status)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else { return };
        if self.game {
            // 关窗仅结束采集；游戏助手仍负责租约和后置清理。
            let _ = thread::Builder::new().name("ssmt4-game-wait".into()).spawn(move || child.wait());
            return;
        }
        stop_group(child);
    }
}

fn stop_group(mut child: Child) {
    // 组长尚未回收，数字 PID 不能指向另一个进程。
    use rustix::process::{Pid, Signal, WaitOptions, kill_process_group, waitpgid};
    let group = Pid::from_child(&child);
    let _ = kill_process_group(group, Signal::KILL);
    let _ = child.wait();
    // 已接管的后代保持和原来相同的回收上限，不能阻止整个业务服务关闭。
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        // 非阻塞等待只回收当前组；组已不存在时直接结束。
        let reaped = rustix::io::retry_on_intr(|| waitpgid(group, WaitOptions::NOHANG));
        match reaped {
            Ok(Some(_)) => (),
            Ok(None) => thread::sleep(Duration::from_millis(10)),
            Err(_) => break,
        }
    }
}
