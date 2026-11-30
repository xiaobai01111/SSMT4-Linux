//! Core 用同一把锁保护运行状态和任务登记表，使提交任务与关闭的先后次序可确定。

mod error_handling;
mod initialization;
mod lifecycle;
mod runtime_state;
mod task_coordination;
#[cfg(test)]
mod test_support;

use std::sync::{Arc, Mutex, MutexGuard};

use error_handling::panic_message;
pub(crate) use error_handling::{CoreError, CoreResult, ErrorCode};
pub(crate) use runtime_state::CoreState;
use task_coordination::Tasks;
pub(crate) use task_coordination::{CancellationToken, TaskHandle};

/// App 在退出路径上调用 stop，取回所有后台任务的最终结果。
pub(crate) struct Core {
    inner: Mutex<Inner>,
}

struct Inner {
    state: CoreState,
    tasks: Tasks,
    failure: Option<CoreError>,
}

impl Core {
    pub(crate) fn new() -> Self {
        Self { inner: Mutex::new(Inner { state: CoreState::Created, tasks: Tasks::default(), failure: None }) }
    }

    /// 取得初始化权后执行启动步骤，成功时进入 Running。
    pub(crate) fn start(&self, initialize: impl FnOnce() -> CoreResult<()>) -> CoreResult<()> {
        initialization::run(self, initialize)
    }

    /// 取消并等待所有任务。关闭中的并发调用返回状态错误，已正常关闭则直接成功。
    pub(crate) fn stop(&self) -> CoreResult<()> {
        lifecycle::stop(self)
    }

    fn lock(&self) -> CoreResult<MutexGuard<'_, Inner>> {
        self.inner.lock().map_err(|_| CoreError::new(ErrorCode::Synchronization, "core state lock poisoned"))
    }

    /// 持锁校验 Running。若中途释放守卫，登记任务前须重新校验，以防 Core 已开始关闭。
    fn lock_for_submission(&self, name: &str) -> CoreResult<MutexGuard<'_, Inner>> {
        let inner = self.lock()?;
        if inner.state != CoreState::Running {
            return Err(CoreError::new(ErrorCode::TaskRejected, format!("cannot start task {name:?} while core is {:?}", inner.state)));
        }
        Ok(inner)
    }
}

impl Inner {
    /// 初始化与关闭共用这条收尾路径，进入 Failed 后保存原错误供后续 stop 取回。
    fn finish(&mut self, result: CoreResult<()>, success: CoreState) -> CoreResult<()> {
        match result {
            Ok(()) => self.state.transition(success),
            Err(error) => {
                self.state
                    .transition(CoreState::Failed)
                    .map_err(|state_error| state_error.context(format!("recording core failure ({error})")))?;
                self.failure = Some(error.clone());
                Err(error)
            }
        }
    }
}

// 当前启动流程只执行问候输出，运行期接口由 Core 测试直接调用。
#[cfg_attr(not(test), expect(dead_code, reason = "当前 App 尚无运行期任务调用方"))]
impl Core {
    /// 读取查询时的状态快照，调用返回后其他线程仍可推进生命周期。
    pub(crate) fn state(&self) -> CoreResult<CoreState> {
        Ok(self.lock()?.state)
    }

    /// 在后台执行任务，返回可单独取消、重复等待的句柄。丢弃句柄后仍由 Core 回收线程。
    pub(crate) fn spawn_task(
        &self,
        name: &str,
        work: impl FnOnce(CancellationToken) -> CoreResult<()> + Send + 'static,
    ) -> CoreResult<Arc<TaskHandle>> {
        task_coordination::spawn(self, name, work)
    }

    /// 统计尚未完成的任务，已完成的失败记录另由关闭流程收集。
    pub(crate) fn running_tasks(&self) -> CoreResult<usize> {
        self.lock()?.tasks.running_count()
    }
}
