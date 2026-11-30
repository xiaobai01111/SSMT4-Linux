//! 助手私有结构帧通过有界队列交给桌面；慢设备不能阻塞业务线程。

use crate::logging::{Event, Level, format::MAX_EVENT_BYTES};
use crossbeam_channel::{Receiver, RecvTimeoutError, SendTimeoutError, Sender, bounded};
use std::{
    io::{self, Write},
    sync::LazyLock,
    thread,
    time::Instant,
};

const CAPACITY: usize = 128;
static RELAY: LazyLock<io::Result<Relay>> = LazyLock::new(|| Relay::start(io::stderr()));

enum Frame {
    Event(Box<Event>),
    Flush(Sender<io::Result<()>>),
}

pub(super) fn submit(event: Event) -> io::Result<()> {
    RELAY.as_ref().map_err(|error| io::Error::from(error.kind()))?.submit(event)
}

pub(super) fn flush(deadline: Instant) -> io::Result<()> {
    // 不启动原本没用过的线程，也不在退出时改写旧协议。
    let Some(tx) = LazyLock::get(&RELAY) else {
        return Ok(());
    };
    tx.as_ref().map_err(|error| io::Error::from(error.kind()))?.flush(deadline)
}

pub(crate) struct Relay(Sender<Frame>);

impl Relay {
    pub(crate) fn start(mut output: impl Write + Send + 'static) -> io::Result<Self> {
        let (tx, rx) = bounded(CAPACITY);
        thread::Builder::new().name("diagnostic-native-relay".into()).spawn(move || run(&rx, &mut output))?;
        Ok(Self(tx))
    }

    pub(crate) fn submit(&self, mut event: Event) -> io::Result<()> {
        event.validate()?;
        // 普通帧不能占满活动管道的保留席位。
        if event.level < Level::Warning && self.0.len() >= CAPACITY * 3 / 4 {
            return Err(overload());
        }
        // 事件在移交给后台编码前限长，排队中的负载也受同一上限约束。
        event.bound();
        self.0.try_send(Frame::Event(Box::new(event))).map_err(|error| match error {
            crossbeam_channel::TrySendError::Full(_) => overload(),
            crossbeam_channel::TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
        })
    }

    pub(crate) fn flush(&self, deadline: Instant) -> io::Result<()> {
        // 排队提交和设备确认共用截止时间，阻塞的转发线程不能延长退出窗口。
        let (reply, done) = bounded(1);
        self.0.send_deadline(Frame::Flush(reply), deadline).map_err(|error| match error {
            SendTimeoutError::Timeout(_) => io::ErrorKind::TimedOut,
            SendTimeoutError::Disconnected(_) => io::ErrorKind::BrokenPipe,
        })?;
        done.recv_deadline(deadline).map_err(|error| match error {
            RecvTimeoutError::Timeout => io::ErrorKind::TimedOut,
            RecvTimeoutError::Disconnected => io::ErrorKind::BrokenPipe,
        })?
    }
}

fn run(rx: &Receiver<Frame>, output: &mut impl Write) {
    let mut device = Device { output, offline: None, buffer: Vec::new() };
    for frame in rx {
        match frame {
            Frame::Event(event) => device.deliver(*event),
            Frame::Flush(reply) => device.acknowledge(reply),
        }
    }
}

struct Device<W> {
    output: W,
    offline: Option<io::ErrorKind>,
    buffer: Vec<u8>,
}

impl<W: Write> Device<W> {
    fn deliver(&mut self, event: Event) {
        if self.offline.is_some() || !encode_frame(event, &mut self.buffer) {
            return;
        }
        // 只保存第一次真实设备错误，继续接收屏障直到确认退出。
        if let Err(error) = self.output.write_all(&self.buffer) {
            self.offline = Some(error.kind());
        }
    }

    fn acknowledge(&mut self, reply: Sender<io::Result<()>>) {
        let result = self.offline.map_or_else(|| self.output.flush(), |kind| Err(kind.into()));
        // 宿主可能先达到关闭期限：回执丢失不应触发递归日志。
        drop(reply.try_send(result));
    }
}

// 复用写入缓冲区，前一条帧的残片不得进入下一次编码。
// JSON 保留原文；终端控制与单行转义由接收端统一处理。
fn encode_frame(event: Event, bytes: &mut Vec<u8>) -> bool {
    bytes.clear();
    let result = serde_json::to_writer(&mut *bytes, &event);
    // 超长帧不能截断成无效 JSON，等待下一条完整事件。
    if result.is_err() || bytes.len() >= MAX_EVENT_BYTES {
        return false;
    }
    bytes.push(b'\n');
    true
}

fn overload() -> io::Error {
    io::Error::from(io::ErrorKind::WouldBlock)
}
