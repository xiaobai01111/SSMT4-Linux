//! 测试以按需释放的 Writer 模拟阻塞，实现不依赖线程调度的输入同步。

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TrySendError, bounded};
use std::{
    io::{self, Write},
    time::Duration,
};

// 超时比被测 flush 的短等待更长；夹具不会先于被测设备自行恢复。
pub(super) const WAIT: Duration = Duration::from_secs(2);

pub(super) struct Blocked {
    entered: Sender<()>,
    release: Receiver<()>,
}

impl Blocked {
    pub fn new() -> (Self, Receiver<()>, Sender<()>) {
        let (mark, entered) = bounded(1);
        let (release, resume) = bounded(1);
        (Self { entered: mark, release: resume }, entered, release)
    }
}

impl Write for Blocked {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> /* n = bytes.len() 表示整条记录获准通过，夹具不保留正文。 */ {
        let released = self.await_release();
        released.map(|()| bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Blocked {
    fn await_release(&self) -> io::Result<()> {
        // 标记通道只供观察第一条写入；重复通知或观察结束均属正常。
        match self.entered.try_send(()) {
            Ok(()) | Err(TrySendError::Full(()) | TrySendError::Disconnected(())) => (),
        }
        match self.release.recv_timeout(WAIT) {
            // 释放令牌或关闭句柄都表示测试允许继续。
            Ok(()) | Err(RecvTimeoutError::Disconnected) => Ok(()),
            Err(RecvTimeoutError::Timeout) => Err(io::Error::from(io::ErrorKind::TimedOut)),
        }
    }
}
