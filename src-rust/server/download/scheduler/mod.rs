//! 一个 Core 后台任务监管有限个文件工人。
//! 所有出队与名额分配在同一把锁内。

mod journal;

use super::super::core::{CancellationToken, Core};
use super::Limits;
use super::persistence::Store;
use super::recovery::{Recovered, RetryState, TransferJournal};
use super::storage::Target;
use super::task::{Task, locked};
use super::transport::rate_limit::GlobalLimiter;
use super::{DownloadError, DownloadSpec, TaskId, TaskSnapshot, job, transport::Client};
use std::collections::{BTreeMap, VecDeque};
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

/// 一次分配给一个任务留出足够的连接，不让已经占有的文件阻塞其他活动文件。
#[derive(Default)]
struct Queue {
    tasks: BTreeMap<TaskId, Arc<Task>>,
    directories: super::destination::DirectoryTurns,
    /// 终态只读。旧阶段没有规格的任务仍保有 ID，不能凭空拼接下载请求。
    history: BTreeMap<TaskId, TaskSnapshot>,
    // 私有成员照常参与队列和控制，但不能出现在下载服务的用户历史中。
    members: std::collections::HashSet<TaskId>,
    pending: VecDeque<Arc<Task>>,
    /// 已无活动连接的任务按单调时钟停放，给等待中的其他文件让出名额。
    delayed: BTreeMap<(Instant, TaskId), Arc<Task>>,
    /// 与队列共锁，保证停止接收后不会登记新任务。
    closed: bool,
    active: u16,
    /// 所有已派任务的连接配额之和，含探测占用。
    reserved: u16,
}

impl Queue {
    /// 独占数据根已取得，在创建第一个网络工人之前完成全部磁盘对账。
    fn recover(store: &Arc<Store>, limiter: &GlobalLimiter) -> io::Result<Self> {
        let db = store.share()?;
        let mut queue = Self::default();
        for item in db.recover()? {
            if db.is_member(item.key.task) {
                queue.members.insert(item.key.task);
            }
            queue.restore_item(item, store, limiter)?;
        }
        Ok(queue)
    }

    // 终态和恢复冲突只保留快照；仅 Run 的活动任务进入等待队列。
    fn restore_item(&mut self, mut item: Recovered, store: &Arc<Store>, limiter: &GlobalLimiter) -> io::Result<()> {
        let id = item.key.task;
        if item.phase.holds_destination() {
            self.directories.hold(item.location.0, id);
        }
        if item.spec.is_none() || item.phase.archived() {
            self.history.insert(id, TaskSnapshot::archived(item));
            return Ok(());
        }
        // Paused 能查询和控制，但只能由用户显式继续。
        let retries = std::mem::take(&mut item.retries);
        let phase = item.phase;
        let task = Arc::new(Task::recovered(item, limiter)?.with_retry(store, retries)?);
        if phase == super::Phase::Queued {
            self.pending.push_back(task.clone());
        }
        self.tasks.insert(id, task);
        Ok(())
    }

    /// 到期只恢复先前仍等待运行的文件，调度排序沿用已有等待队列。
    fn wake_retries(&mut self, now: Instant) {
        while self.delayed.first_key_value().is_some_and(|((when, _), _)| *when <= now) {
            let (_, task) = self.delayed.pop_first().expect("已确认定时器存在");
            if task.retry_ready() {
                self.pending.push_back(task);
            }
        }
    }

    /// 延后整份文件时所有连接已经收回。保留任务身份，只归还本次执行配额。
    fn settle(&mut self, task: Arc<Task>, outcome: (Result<(u64, super::Integrity), DownloadError>, Option<&TransferJournal>)) {
        let (result, database) = outcome;
        match result {
            Err(DownloadError::Backoff { until, reason }) if task.defer(reason.clone()) => {
                self.delayed.insert((until, task.snapshot().id), task);
                return;
            }
            Err(DownloadError::Backoff { .. }) => task.finish(Err(io::Error::from(io::ErrorKind::Interrupted).into()), database),
            other => task.finish(other, database),
        }
        self.archive_finished(task.snapshot());
    }

    /// 历史只保留轻量快照；完成的任务可释放重试、来源、分块清单和限速桶。
    fn archive_finished(&mut self, snapshot: TaskSnapshot) {
        if snapshot.phase.archived() || snapshot.publication_failed() {
            let id = snapshot.id;
            if let Some(done) = self.tasks.remove(&id)
                && !snapshot.phase.holds_destination()
            {
                self.directories.release(done.destination.0, id);
            }
            self.pending.retain(|task| task.key().task != id);
            self.history.insert(id, snapshot);
        }
    }

    /// 跳过控制操作已撤销的条目，再按剩余连接数为本轮发放配额。
    fn next_item(&mut self, limits: Limits) -> Option<(Arc<Task>, u16)> {
        self.wake_retries(Instant::now());
        let task = self.next_file()?;
        let lanes = self.connection_quota(task.spec.connections, limits);
        self.active += 1;
        self.reserved += lanes;
        Some((task, lanes))
    }

    // 每个尚未派发的文件至少保留一个探测连接，当前文件只能使用剩余预算。
    fn connection_quota(&self, requested: Option<u16>, limits: Limits) -> u16 {
        let other_slots = limits.active_tasks - self.active - 1;
        let available = limits.connections - self.reserved - other_slots;
        requested.unwrap_or(limits.per_file).min(limits.per_file).min(available)
    }

    /// 不确定叶名是否等价时，保持同目录最早任务的所有权；其他目录仍可以派工。
    fn next_file(&mut self) -> Option<Arc<Task>> {
        loop {
            let ready =
                self.pending.iter().position(|task| task.parallel_names || self.directories.first(task.destination.0, task.key().task))?;
            let task = self.pending.remove(ready)?;
            if task.start() {
                return Some(task);
            }
        }
    }
}

pub(super) struct Scheduler {
    closing: std::sync::atomic::AtomicBool,
    queue: Mutex<Queue>,
    ready: Condvar,
    limits: Limits,
    client: Client,
    limiter: GlobalLimiter,
    store: Arc<Store>,
}

impl Scheduler {
    /// 生命周期先进入 Running，才能登记长期调度任务。
    pub(super) fn attach(core: &Core, client: Client, runtime: (Limits, Store)) -> Result<Arc<Self>, DownloadError> {
        let (limits, storage) = runtime;
        let limits = limits.checked()?;
        let store = Arc::new(storage);
        // 日志恢复失败时，不得创建空调度器替代该数据根。
        let limiter = GlobalLimiter::new(limits.global_bytes_per_second);
        let queue = Queue::recover(&store, &limiter)?;
        let shared =
            Arc::new(Self { closing: false.into(), queue: Mutex::new(queue), ready: Condvar::new(), limits, client, limiter, store });
        // Core 任务持有服务到最后一个网络工人退出。
        let service = shared.clone();
        core.spawn_task("download", move |token| service.run(&token)).map_err(io::Error::other)?;
        Ok(shared)
    }

    /// 提交、目标占用和加入等待队列构成单一临界区。
    pub(super) fn submit(&self, spec: DownloadSpec, owner: super::game_members::Submitter<'_>) -> Result<TaskId, DownloadError> {
        let spec = spec.validated()?;
        let target = Target::anchor(&spec.target)?;
        let mut queue = locked(&self.queue);
        if queue.closed {
            return Err(DownloadError::Closed);
        }
        let destination = target.location()?;
        owner.check(destination.0)?;
        let db = self.store.share()?;
        let limiter = self.limiter.task(spec.bytes_per_second.unwrap_or(0));
        let id = owner.reserve(&db, &target, &spec)?;
        if matches!(owner, super::game_members::Submitter::Member(..)) {
            queue.members.insert(id);
        }
        queue.directories.hold(destination.0, id);
        let task = Arc::new(
            Task::queued(id, spec, (destination, limiter, target.parallel_names())).with_retry(&self.store, RetryState::default())?,
        );
        queue.tasks.insert(id, task.clone());
        queue.pending.push_back(task);
        self.ready.notify_one();
        Ok(id)
    }

    /// 同一临界区决定使用归档快照还是活动任务。等待不会阻塞别的任务归档。
    fn observe(&self, id: TaskId, sample: fn(&Task) -> TaskSnapshot) -> Result<TaskSnapshot, DownloadError> {
        let active = {
            let queue = locked(&self.queue);
            if let Some(done) = queue.history.get(&id) {
                return Ok(done.clone());
            }
            let found = queue.tasks.get(&id).cloned();
            found.ok_or(DownloadError::UnknownTask)?
        };
        Ok(sample(&active))
    }

    pub(super) fn snapshot(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.observe(id, Task::snapshot)
    }

    pub(super) fn wait(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.observe(id, Task::settled)
    }

    pub(super) fn list(&self) -> Vec<TaskSnapshot> {
        let queue = locked(&self.queue);
        // 排序同时覆盖上次进程和当前进程创建的任务 ID。
        let mut snapshots: Vec<_> = queue.history.iter().filter(|(id, _)| !queue.members.contains(*id)).map(|(_, s)| s.clone()).collect();
        snapshots.extend(queue.tasks.iter().filter(|(id, _)| !queue.members.contains(*id)).map(|(_, task)| task.snapshot()));
        snapshots.sort_by_key(|task| task.id);
        snapshots
    }

    /// 唤醒所有还没有领到任务的文件工人。
    pub(super) fn stop_accepting(&self) {
        let mut queue = locked(&self.queue);
        queue.closed = true;
        self.closing.store(true, std::sync::atomic::Ordering::Release);
        self.ready.notify_all();
    }

    /// 空闲线程等待有上限，保证 Core 可单独触发停止并等待全部工作者。
    fn claim(&self, token: &CancellationToken) -> Option<(Arc<Task>, u16)> {
        let mut queue = locked(&self.queue);
        loop {
            if queue.closed || token.is_cancelled() {
                return None;
            }
            if let Some(item) = queue.next_item(self.limits) {
                return Some(item);
            }
            queue = self.ready.wait_timeout(queue, Duration::from_millis(50)).unwrap_or_else(std::sync::PoisonError::into_inner).0;
        }
    }

    /// 单文件错误或 panic 只结算该任务，后续文件仍可取得名额。
    fn work(&self, token: &CancellationToken) {
        while let Some((task, lanes)) = self.claim(token) {
            // 每个文件工人只在本轮持有日志的活跃引用。
            let shared = self.store.share();
            let result = shared
                .as_ref()
                .map(|db| self.execute_file(&task, (lanes, token, db)))
                .unwrap_or_else(|error| Err(io::Error::other(error.to_string()).into()));
            // 停机中断不占用用户取消或失败语义，日志保留最后完成的代号。
            let closing = token.is_cancelled() || self.closing.load(std::sync::atomic::Ordering::Acquire);
            // 网络额度已耗尽不是停机中断；即使同时关闭也要记录用户继续前禁止联网。
            let settled = result.is_ok() || matches!(result, Err(DownloadError::NetworkPaused(_)));
            let database = shared.as_ref().ok().filter(|_| !closing || settled);
            // 与 submit 占用检查使用同样的锁顺序；完成后始终归还本次实际预留数。
            let mut queue = locked(&self.queue);
            queue.settle(task, (result, database));
            queue.active -= 1;
            queue.reserved -= lanes;
            self.ready.notify_all();
        }
    }

    fn execute_file(
        &self,
        task: &Task,
        run: (u16, &CancellationToken, &TransferJournal),
    ) -> Result<(u64, super::Integrity), DownloadError> {
        let (lanes, token, database) = run;
        let stop = || self.closing.load(std::sync::atomic::Ordering::Acquire) || token.is_cancelled();
        catch_unwind(AssertUnwindSafe(|| {
            let scoped = self.scoped_client(task, database);
            job::run_task(scoped.as_ref().unwrap_or(&self.client), task, (lanes, &stop, database))
        }))
        .unwrap_or_else(|_| Err(io::Error::other("下载工人意外结束").into()))
    }

    // 业务源策略与停止捕获分开；恢复使用同一份冻结的传输约束。
    fn scoped_client(&self, task: &Task, database: &TransferJournal) -> Option<Client> {
        if task.spec.launcher_installer {
            return Some(self.client.launcher_installer());
        }
        database.member_is_migoto(task.key().task).map(|migoto| self.client.member(migoto))
    }

    /// 创建部分工人后遇到系统线程上限时，将原始错误交回作用域并触发收尾。
    fn launch_workers<'s>(&'s self, scope: &'s thread::Scope<'s, '_>, token: &'s CancellationToken) -> io::Result<()> {
        for _ in 0..self.limits.active_tasks {
            thread::Builder::new().name("download-file".into()).spawn_scoped(scope, || self.work(token))?;
        }
        Ok(())
    }

    /// 线程创建失败也封闭队列，已启动的兄弟线程可以离开作用域。
    fn run(&self, token: &CancellationToken) -> super::super::core::CoreResult<()> {
        let launched = thread::scope(|scope| self.launch_workers(scope, token).inspect_err(|_| self.stop_accepting()));
        let mut queue = locked(&self.queue);
        queue.closed = true;
        // 将尚未派工的等待者也唤醒，避免 wait 在服务退出后继续挂起。
        let deferred = std::mem::take(&mut queue.delayed).into_values();
        for task in queue.pending.drain(..).chain(deferred) {
            task.finish(Err(DownloadError::Closed), None);
        }
        // 已经 join 全部工作者，关闭后的服务还有快照可查，但不应持有暂停文件的 FD。
        for (id, task) in std::mem::take(&mut queue.tasks) {
            queue.history.insert(id, task.snapshot());
        }
        launched.map_err(|e| super::super::core::CoreError::new(super::super::core::ErrorCode::TaskSpawn, e))
    }
}

impl Scheduler {
    /// 在队列锁内更新控制状态，防止 claim 与暂停或取消同时分配同一个任务。
    pub(super) fn control(&self, id: TaskId, command: super::task::Command) -> Result<TaskSnapshot, DownloadError> {
        let mut queue = locked(&self.queue);
        if queue.closed {
            return Err(DownloadError::Closed);
        }
        // 对归档任务返回原阶段，日志没有新写入。
        let frozen = queue.history.get(&id);
        if let Some(snapshot) = frozen {
            snapshot.phase.after(command)?;
            return Ok(snapshot.clone());
        }
        let entry = queue.tasks.get(&id);
        let task = entry.cloned().ok_or(DownloadError::UnknownTask)?;
        let database = self.store.share()?;
        let (state, enqueue) = task.control(command, &database)?;
        if state.phase != super::Phase::Backoff {
            queue.delayed.retain(|(_, task_id), _| *task_id != id);
        }
        if enqueue {
            // 清除暂停前留在队列的副本，只允许下一次执行持有一个任务槽。
            queue.pending.retain(|queued| !Arc::ptr_eq(queued, &task));
            queue.pending.push_back(task);
        }
        queue.archive_finished(state.clone());
        self.ready.notify_all();
        Ok(state)
    }
}
