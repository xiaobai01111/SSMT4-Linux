//! 两层下载限速为所有实体正文共用。任务退出后撤销其等待申请和独有额度。

mod bucket;
mod fair;

use super::{Stop, TransferError, check_stop};
use fair::{Fair, Request};
use std::{
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

/// 限制等令牌期间观察控制信号的最长间隔。
const CANCEL_POLL: Duration = Duration::from_millis(20);

/// 由服务持有的全局桶。所有从这个对象创建的任务在同一临界区获取额度。
pub(in super::super) struct GlobalLimiter {
    shared: Arc<Shared>,
    limited: bool,
}

impl GlobalLimiter {
    pub(in super::super) fn new(bytes_per_second: u64) -> Self {
        let fair = Fair::new(bytes_per_second, Instant::now());
        Self { shared: Arc::new(Shared { fair: Mutex::new(fair), changed: Condvar::new() }), limited: bytes_per_second != 0 }
    }

    /// 每项任务只创建一次。暂停与继续保留独立桶，不能额外获得本地初始突发。
    pub(in super::super) fn task(&self, bytes_per_second: u64) -> TaskLimiter {
        // Arc 的稳定分配地址只作键值，不解引用地址。活跃任务持有该分配直到撤销。
        let id = Arc::new(());
        let key = Arc::as_ptr(&id) as usize;
        self.shared.state().add_task(key, bytes_per_second, Instant::now());
        TaskLimiter { id, shared: self.shared.clone(), limited: self.limited || bytes_per_second != 0 }
    }
}

/// 所有任务使用同一个轮转状态和唤醒信号。
struct Shared {
    fair: Mutex<Fair>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, Fair> {
        self.fair.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 未轮到本线程但已有可派额度时，等轮转信号；避免零延迟反复争锁。
    fn wait(&self, mut state: MutexGuard<'_, Fair>, now: Instant) {
        let next = state.delay(now);
        let interval = if next.is_zero() { CANCEL_POLL } else { next.min(CANCEL_POLL) };
        let wake = self.changed.wait_timeout(state, interval);
        drop(wake.unwrap_or_else(std::sync::PoisonError::into_inner));
    }
}

/// 同一任务的探测、Range 和顺序流借用同一个桶，切源不重置。
pub(in super::super) struct TaskLimiter {
    id: Arc<()>,
    shared: Arc<Shared>,
    limited: bool,
}

impl TaskLimiter {
    /// 申请已读正文的交付额度。等待时不持有连接池锁，也不计入网络时限。
    pub(super) fn permit(&self, maximum: usize, stop: &Stop<'_>) -> Result<usize, TransferError> {
        check_stop(stop)?;
        if !self.limited || maximum == 0 {
            return Ok(maximum);
        }
        let mut waiting = Waiting::new(self, thread::current().id());
        self.await_permit(maximum, stop, &mut waiting)
    }

    fn await_permit(&self, maximum: usize, stop: &Stop<'_>, waiting: &mut Waiting<'_>) -> Result<usize, TransferError> {
        loop {
            // 停止条件由任务所有者提供，必须在限速锁外检查。
            check_stop(stop)?;
            let mut fair = self.shared.state();
            let now = Instant::now();
            if let Some(allowed) = fair.grant(waiting.request, maximum, now) {
                waiting.pending = false;
                self.shared.changed.notify_all();
                return Ok(allowed);
            }
            self.shared.wait(fair, now);
        }
    }
}

impl Drop for TaskLimiter {
    fn drop(&mut self) {
        // 获取许可借用任务桶。独有桶的所有者释放时，不再有任何注册的等待者。
        self.shared.state().remove_task(Arc::as_ptr(&self.id) as usize);
    }
}

/// 当前线程的申请票据。尚未完成的队列项在出错或停止时撤回。
struct Waiting<'a> {
    shared: &'a Shared,
    request: Request,
    pending: bool,
}

impl<'a> Waiting<'a> {
    fn new(task: &'a TaskLimiter, worker: thread::ThreadId) -> Self {
        let request = Request { task: Arc::as_ptr(&task.id) as usize, worker };
        task.shared.state().enqueue(request);
        // 新任务在已有任务退避时也可能获得当前可用的一份许可。
        task.shared.changed.notify_all();
        Self { shared: &task.shared, request, pending: true }
    }
}

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        // 中途停止的申请立即让出轮次，唤醒本组及其他任务。
        if self.pending {
            self.shared.state().cancel(self.request);
            self.shared.changed.notify_all();
        }
    }
}

#[cfg(test)]
mod tests;
