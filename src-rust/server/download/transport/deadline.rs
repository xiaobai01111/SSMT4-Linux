//! 同步 HTTP 的解析、握手与正文读取共享本次调用的截止时间和停止条件。

use super::Stop;
use std::{
    cell::Cell,
    io, ptr,
    time::{Duration, Instant},
};
use ureq::{Error, Timeout, unversioned::transport::NextTimeout};

struct Scope<'a> {
    until: Instant,
    stop: &'a Stop<'a>,
    stage: Cell<Option<Deadline>>,
}

thread_local! {
    // ureq 的共享连接器不接收任务参数；只在当前同步调用栈借用它们，不绑定到池中连接。
    static ACTIVE: Cell<*const ()> = const { Cell::new(ptr::null()) };
}

struct Restore(*const ());

impl Drop for Restore {
    fn drop(&mut self) {
        ACTIVE.set(self.0);
    }
}

/// 退出（包括 panic）先恢复外层上下文，再释放当前栈帧中的借用。
pub(super) fn during<T>(budget: Duration, stop: &Stop<'_>, operation: impl FnOnce() -> T) -> T {
    let scope = Scope { until: Instant::now() + budget, stop, stage: Cell::new(None) };
    let _restore = Restore(ACTIVE.replace(ptr::from_ref(&scope).cast()));
    operation()
}

/// 回调只在当前线程及借用范围内运行；作用域指针不交给连接池。
fn checkpoint<T>(inspect: impl FnOnce(&Scope<'_>) -> T) -> Result<T, Error> {
    let pointer = ACTIVE.get();
    if pointer.is_null() {
        return Err(io::Error::other("缺少网络操作上下文").into());
    }
    // SAFETY: 只有 during 能安装此指针；Restore 在 scope 销毁前清除它，也支持嵌套调用。
    let scope = unsafe { &*pointer.cast::<Scope<'_>>() };
    // Interrupted 可被 TLS 当成 EINTR 自动重试；明确中止后由外层映射回任务停止。
    if (scope.stop)() {
        return Err(io::Error::from(io::ErrorKind::ConnectionAborted).into());
    }
    Ok(inspect(scope))
}

/// 一次底层阻塞点同时受 HTTP 阶段时限和调用方（单跳或单次读取）时限约束。
#[derive(Clone, Copy)]
pub(super) struct Deadline {
    until: Instant,
    reason: Timeout,
}

impl Deadline {
    pub(super) fn new(timeout: NextTimeout) -> Result<Self, Error> {
        checkpoint(|scope| {
            // TLS 多次读写复用 Connect 预算，不因收到部分握手数据而重置。
            let reason = if timeout.after.is_not_happening() { Timeout::RecvBody } else { timeout.reason };
            let until = Instant::now().checked_add(*timeout.after).map_or(scope.until, |t| t.min(scope.until));
            let previous = scope.stage.get().filter(|stage| stage.reason == reason);
            let stage = Self { until: previous.map_or(until, |p| until.min(p.until)), reason };
            scope.stage.set(Some(stage));
            stage
        })
    }

    /// 多地址共用一个连接阶段，不能让首地址耗尽所有候选的机会。
    pub(super) fn share(self, count: u32) -> Result<Self, Error> {
        Ok(Self { until: Instant::now() + self.remaining()? / count, ..self })
    }

    pub(super) fn remaining(self) -> Result<Duration, Error> {
        checkpoint(|_| ())?;
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() { Err(Error::Timeout(self.reason)) } else { Ok(left) }
    }
}
