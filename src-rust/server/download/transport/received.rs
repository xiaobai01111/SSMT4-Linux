//! 实体字节的接收与在途管理。只统计实际读出的正文，不把请求次数折算成下载量。

use super::{Stop, TransferError, TransferEvent, rate_limit::TaskLimiter};
use std::cell::Cell;

pub(super) type Observer<'a> = dyn Fn(TransferEvent) + Sync + 'a;

/// 每次读取持有当前连接的停止条件，停用的工人不能继续交付网络数据。
pub(super) struct Reading<'a> {
    pub(super) stop: &'a Stop<'a>,
    pub(super) timeout: std::time::Duration,
    pub(super) observer: Option<&'a Observer<'a>>,
    pub(super) ticket: Option<&'a InFlight<'a>>,
    pub(super) limiter: Option<&'a TaskLimiter>,
}

impl Reading<'_> {
    /// 许可从实际预读字节中领取，避免慢连接在 socket 等待时垄断全局令牌。
    pub(super) fn permit(&self, amount: usize) -> Result<usize, TransferError> {
        match self.limiter {
            Some(limiter) => limiter.permit(amount, self.stop),
            None => Ok(amount),
        }
    }

    /// 回调由网络线程同步调用。调用者可在控制线程独立查询原子计数。
    pub(super) fn record(&self, bytes: usize) {
        if bytes == 0 {
            return;
        }
        if let Some(ticket) = self.ticket {
            ticket.add(bytes);
        } else if let Some(observer) = self.observer {
            observer(TransferEvent::Received { bytes, buffered: false });
        }
    }
}

/// 与当前读取的完整块同寿命。无论中断、哈希错误还是通道关闭，都只释放一次。
pub(super) struct InFlight<'a> {
    observer: Option<&'a Observer<'a>>,
    pending: Cell<usize>,
}

impl<'a> InFlight<'a> {
    pub(super) fn new(observer: Option<&'a Observer<'a>>) -> Self {
        Self { observer, pending: Cell::new(0) }
    }

    /// 计数修改先于通知，异常退出也由当前私有缓冲负责回收。
    fn add(&self, bytes: usize) {
        let pending = self.pending.get();
        self.pending.set(pending + bytes);
        if let Some(observer) = self.observer {
            observer(TransferEvent::Received { bytes, buffered: true });
        }
    }
}

impl Drop for InFlight<'_> {
    fn drop(&mut self) {
        let bytes = self.pending.get();
        if let Some(observer) = self.observer
            && bytes != 0
        {
            observer(TransferEvent::Released { bytes });
        }
    }
}

/// 传输线程只发送完整块，持有回执直至接收者取得写权限。
pub(super) struct ReceivedBlock<'a> {
    pub(super) bytes: Vec<u8>,
    pub(super) ticket: InFlight<'a>,
}

impl ReceivedBlock<'_> {
    /// 转给暂存前先解除在途计数，避免确认完成后重复统计这个块。
    pub(super) fn release(self) -> Vec<u8> {
        let Self { bytes, ticket } = self;
        drop(ticket);
        bytes
    }
}
