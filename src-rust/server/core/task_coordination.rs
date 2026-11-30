//! 后台任务的执行、取消与等待。
//! 提交者与 Core 各持一份任务句柄。即使提交者丢弃句柄，关闭 Core 时仍能取回任务结果。

use super::{Core, CoreError, CoreResult, ErrorCode, panic_message};
use std::{
    collections::{HashMap, hash_map::Entry},
    sync::{
        Arc, Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle, ThreadId},
};

type Worker = JoinHandle<CoreResult<()>>;

/// 每次提交都会创建独立的取消标志，只有同一任务的令牌副本共享它。
#[derive(Clone, Default)]
pub(crate) struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    /// 任务在能安全退出的位置查询此标志，然后自行收尾并返回。
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// 在提交者和关闭线程之间共享一次线程回收，以及这次执行的最终结果。
pub(crate) struct TaskHandle {
    name: String,
    id: ThreadId,
    token: CancellationToken,
    /// 首个等待者取走线程句柄。此字段变为空时，线程仍可能正在运行。
    worker: Mutex<Option<Worker>>,
    outcome: OnceLock<CoreResult<()>>,
}

impl TaskHandle {
    /// 成功创建线程之后才构造可登记的句柄。创建失败时，错误带有提交时的任务名。
    fn spawn(name: &str, work: impl FnOnce(CancellationToken) -> CoreResult<()> + Send + 'static) -> CoreResult<Arc<Self>> {
        let token = CancellationToken::default();
        let worker_token = token.clone();
        let worker = thread::Builder::new()
            .spawn(move || work(worker_token))
            .map_err(|cause| CoreError::new(ErrorCode::TaskSpawn, cause).context(format!("spawn task {name:?}")))?;
        Ok(Arc::new(Self {
            name: name.to_owned(),
            id: worker.thread().id(),
            token,
            worker: Mutex::new(Some(worker)),
            outcome: OnceLock::new(),
        }))
    }

    /// 重复调用只会设置同一个标志。需要确认任务已经退出时，再调用 `wait`。
    pub(crate) fn cancel(&self) {
        self.token.0.store(true, Ordering::Release);
    }

    /// 等到任务退出。所有等待者都能取到任务返回的错误或线程 panic 的原因。
    pub(crate) fn wait(&self) -> CoreResult<()> {
        // 必须在进入 OnceLock 前识别自身，否则本线程可能等着另一个等待者回收自己。
        if self.id == thread::current().id() {
            return Err(CoreError::new(ErrorCode::Lifecycle, format!("task {:?} cannot wait for itself", self.name)));
        }
        // 任务调用者和关闭流程共享同一次 join 及其结果。
        self.outcome
            .get_or_init(|| {
                // 取走 JoinHandle 后即释放互斥锁，其他线程在 join 期间仍可查询进度。
                let worker =
                    self.lock_worker()?.take().ok_or_else(|| CoreError::new(ErrorCode::Synchronization, "missing task thread handle"))?;
                match worker.join() {
                    Ok(result) => result,
                    Err(panic) => Err(CoreError::new(ErrorCode::TaskPanicked, panic_message(panic))),
                }
                .map_err(|error| error.context(format!("task {:?}", self.name)))
            })
            .clone()
    }

    fn lock_worker(&self) -> CoreResult<MutexGuard<'_, Option<Worker>>> {
        self.worker.lock().map_err(|_| CoreError::new(ErrorCode::Synchronization, "task handle lock poisoned"))
    }

    /// 句柄被取走后，以结果是否已经写入为准，避免把正在 join 的任务提前算作完成。
    fn is_finished(&self) -> CoreResult<bool> {
        Ok(match self.lock_worker()?.as_ref() {
            Some(worker) => worker.is_finished(),
            None => self.outcome.get().is_some(),
        })
    }

    /// 已知失败留到关闭时报告。尚未取得结果的线程只有在执行结束后才进入回收名单。
    fn is_reap_candidate(&self) -> CoreResult<bool> {
        if let Some(result) = self.outcome.get() {
            return Ok(result.is_ok());
        }
        self.is_finished()
    }
}

/// 用线程 ID 登记任务，既能识别任务自身，也允许多个任务使用相同的显示名称。
#[derive(Default)]
pub(super) struct Tasks {
    by_thread: HashMap<ThreadId, Arc<TaskHandle>>,
}

impl Tasks {
    /// 回收名单在锁外生成，另一提交者可能已清理其中的任务。只移除仍存在的登记项。
    fn forget_successful(&mut self, finished: &[Arc<TaskHandle>]) {
        for task in finished {
            if let Entry::Occupied(registration) = self.by_thread.entry(task.id) {
                registration.remove_entry();
            }
        }
    }

    /// 登记表还保留已失败的任务，因此运行数需逐项查询完成状态。
    pub(super) fn running_count(&self) -> CoreResult<usize> {
        let mut count = 0;
        for task in self.by_thread.values() {
            if !task.is_finished()? {
                count += 1;
            }
        }
        Ok(count)
    }

    /// 关闭流程用此检查阻止工作线程等待自身退出。
    pub(super) fn contains_current_thread(&self) -> bool {
        self.by_thread.contains_key(&thread::current().id())
    }

    /// 向整批任务发出取消请求，返回可在 Core 锁外逐个等待的句柄。
    pub(super) fn cancel_all(&self) -> Vec<Arc<TaskHandle>> {
        let tasks: Vec<_> = self.by_thread.values().cloned().collect();
        for task in &tasks {
            task.cancel();
        }
        tasks
    }

    /// 等完所有任务再报告失败，单个任务失败时沿用它的错误码。
    pub(super) fn wait_all(tasks: &[Arc<TaskHandle>]) -> CoreResult<()> {
        let mut failures = tasks.iter().filter_map(|task| task.wait().err());
        let Some(first) = failures.next() else {
            return Ok(());
        };
        let Some(second) = failures.next() else {
            return Err(first);
        };
        // 只有多个任务失败时才建错误列表，收集迭代器的剩余部分会继续等待其余任务。
        let errors = [first, second].into_iter().chain(failures).collect();
        Err(CoreError::TaskFailures(errors))
    }
}

/// 提交新任务时顺带回收已结束的成功任务，为关闭流程保留所有失败结果。
pub(super) fn spawn(
    core: &Core,
    name: &str,
    work: impl FnOnce(CancellationToken) -> CoreResult<()> + Send + 'static,
) -> CoreResult<Arc<TaskHandle>> {
    let mut inner = core.lock_for_submission(name)?;
    let mut finished = Vec::new();
    for task in inner.tasks.by_thread.values() {
        if task.is_reap_candidate()? {
            finished.push(Arc::clone(task));
        }
    }
    if !finished.is_empty() {
        drop(inner);
        // 成功的任务可移出登记表。失败的结果保留到关闭时一并返回。
        finished.retain(|task| task.wait().is_ok());
        // 在锁外回收旧任务时，另一个线程可能已开始关闭 Core，必须重新确认仍可提交。
        inner = core.lock_for_submission(name)?;
        inner.tasks.forget_successful(&finished);
    }
    // 创建和登记共用一次持锁区间，保证关闭线程能看到每一个接受的任务。
    let task = TaskHandle::spawn(name, work)?;
    inner.tasks.by_thread.insert(task.id, Arc::clone(&task));
    Ok(task)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::core::{
        CoreState,
        test_support::{channel, running_core, signal},
    };
    use std::io;

    /// 用输入通道控制第一个任务的结束时刻，分别检验运行计数、重复等待和下一次提交时的回收。
    #[test]
    fn tracks_executes_and_reaps_successful_tasks() -> CoreResult<()> {
        let core = running_core()?;
        let (supply_input, wait_for_input) = channel::<i32>("worker input");
        let (return_answer, wait_for_answer) = channel::<i32>("doubled input");
        let first = core.spawn_task("first", move |_| return_answer(wait_for_input()? * 2))?;
        assert_eq!(core.running_tasks()?, 1);
        supply_input(21)?;
        first.wait()?;
        first.wait()?;
        assert_eq!(wait_for_answer()?, 42);
        assert_eq!(core.running_tasks()?, 0);
        core.spawn_task("second", |_| Ok(()))?.wait()?;
        assert_eq!(core.lock()?.tasks.by_thread.len(), 1);
        core.stop()
    }

    /// 同时保留两个任务，检查对其中一个重复发起取消时，另一个仍可正常工作。
    #[test]
    fn explicit_cancellation_only_reaches_the_selected_task() -> CoreResult<()> {
        let core = running_core()?;
        let (release, wait_for_release) = signal("check selected task cancellation");
        let selected = core.spawn_task("selected", move |token| {
            wait_for_release()?;
            assert!(token.is_cancelled());
            Ok(())
        })?;
        selected.cancel();
        selected.cancel();
        core.spawn_task("other", |token| {
            assert!(!token.is_cancelled());
            Ok(())
        })?
        .wait()?;
        release()?;
        selected.wait()?;
        core.stop()
    }

    /// 业务错误已被提交者读取后，还要经历一次新提交，才能检验回收逻辑确实保留了失败。
    #[test]
    fn worker_error_reaches_waiter_and_shutdown_with_the_same_code() -> CoreResult<()> {
        let core = running_core()?;
        let task = core.spawn_task("reader", |_| Err(CoreError::new(ErrorCode::TaskFailed, io::Error::other("read failed"))))?;
        let error = task.wait().unwrap_err();
        let task_message = error.to_string();
        assert_eq!(error.code(), ErrorCode::TaskFailed);
        assert!(task_message.contains("reader"), "{task_message}");
        assert!(task_message.contains("read failed"), "{task_message}");
        core.spawn_task("next", |_| Ok(()))?.wait()?;
        let shutdown = core.stop().unwrap_err();
        let shutdown_message = shutdown.to_string();
        assert_eq!(shutdown.code(), error.code());
        assert!(shutdown_message.contains(&task_message), "{shutdown_message}");
        assert_eq!(core.state()?, CoreState::Failed);
        assert_eq!(core.stop().unwrap_err().to_string(), shutdown_message);
        Ok(())
    }

    /// 线程展开产生的 panic 应通过句柄和关闭接口暴露同一个错误码。
    #[test]
    fn task_panic_becomes_a_task_error() -> CoreResult<()> {
        let core = running_core()?;
        let task = core.spawn_task("panicking worker", |_| panic!("worker panic"))?;
        let error = task.wait().unwrap_err();
        assert_eq!(error.code(), ErrorCode::TaskPanicked);
        assert!(error.to_string().contains("worker panic"));
        assert_eq!(core.stop().unwrap_err().code(), ErrorCode::TaskPanicked);
        assert_eq!(core.state()?, CoreState::Failed);
        Ok(())
    }

    /// 丢弃所有句柄，确认关闭流程在发现多个失败后仍会收集其余任务的原因。
    #[test]
    fn shutdown_collects_all_failures_including_unobserved_tasks() -> CoreResult<()> {
        let core = running_core()?;
        core.spawn_task("returned error", |_| Err(CoreError::new(ErrorCode::TaskFailed, "bad input")))?;
        core.spawn_task("unobserved panic", |_| panic!("panic detail"))?;
        core.spawn_task("last error", |_| Err(CoreError::new(ErrorCode::TaskFailed, "write failed")))?;
        let error = core.stop().unwrap_err();
        assert_eq!(error.code(), ErrorCode::MultipleTaskFailures);
        // 登记表按哈希遍历，验证每个原因都出现即可，错误之间没有固定顺序。
        for detail in
            ["3 background tasks failed", "returned error", "bad input", "unobserved panic", "panic detail", "last error", "write failed"]
        {
            assert!(error.to_string().contains(detail), "{error}");
        }
        assert_eq!(core.running_tasks()?, 0);
        assert_eq!(core.state()?, CoreState::Failed);
        Ok(())
    }

    /// 线程启动后才有句柄可传回，用通道让它在自身上下文中尝试等待。
    #[test]
    fn task_cannot_wait_for_its_own_handle() -> CoreResult<()> {
        let core = running_core()?;
        let (deliver_handle, own_handle) = channel::<Arc<TaskHandle>>("own task handle");
        let task = core.spawn_task("self-wait", move |_| {
            assert_eq!(own_handle()?.wait().unwrap_err().code(), ErrorCode::Lifecycle);
            Ok(())
        })?;
        deliver_handle(task)?;
        core.stop()
    }
}
