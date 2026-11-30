//! 调度器保存任务目录，调用者与工人通过每个任务自己的锁观察执行状态。

pub(super) use super::control::Command;
use super::persistence::{RunJournal, Store};
use super::recovery::{Change, Generation, Intent, PreparedPublication, Recovered, RetryState, TransferJournal};
use super::storage::{Identity, Target};
use super::{DownloadError, DownloadSpec, Integrity, Phase, TaskId, TaskSnapshot};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Instant;
use std::{ffi::OsString, io};

pub(super) type Destination = (Identity, OsString);

/// Mutex 的持有期仅包括状态变化；网络传输和文件同步期间均可查询快照。
pub(super) struct Task {
    pub(super) spec: DownloadSpec,
    /// 一轮自动派工共享预算。普通暂停和切源不补充次数，网络耗尽须显式确认。
    pub(super) retry: super::transport::RetryBudget,
    pub(super) destination: Destination,
    pub(super) parallel_names: bool,
    /// 整个任务及其重新派发的连接共用一份任务额度。
    pub(super) limiter: super::transport::rate_limit::TaskLimiter,
    // 这里只保护代号，控制不会等待可能正在同步文件的 Saved 锁。
    generation: Arc<Mutex<Generation>>,
    /// 该锁只交给当前执行线程，任何控制调用都不会等候磁盘读写。
    pub(super) saved: Mutex<super::job::Saved>,
    meter: Mutex<super::progress::Meter>,
    writes: Mutex<super::progress::Meter>,
    state: Mutex<TaskSnapshot>,
    changed: Condvar,
}

pub(super) fn locked<T>(value: &Mutex<T>) -> MutexGuard<'_, T> {
    // 用户代码不在这些锁内执行，工人 panic 后仍需释放名额并记录失败原因。
    value.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Task {
    /// 在队列登记之前创建可供多个线程同时观察的状态。
    pub(super) fn queued(
        id: TaskId,
        spec: DownloadSpec,
        assignment: (Destination, super::transport::rate_limit::TaskLimiter, bool),
    ) -> Self {
        let (destination, limiter, parallel_names) = assignment;
        let snapshot = TaskSnapshot::queued(id, spec.expected_length);
        Self {
            spec,
            retry: Default::default(),
            destination,
            parallel_names,
            limiter,
            generation: Arc::new(Mutex::new(Generation::initial(id))),
            saved: Mutex::default(),
            writes: Mutex::new(super::progress::Meter::new(Instant::now())),
            meter: Mutex::new(super::progress::Meter::new(Instant::now())),
            state: Mutex::new(snapshot),
            changed: Condvar::new(),
        }
    }

    pub(super) fn journal<'a>(&'a self, store: &'a TransferJournal) -> RunJournal<'a> {
        RunJournal::new(store, &self.generation)
    }

    // 只有建立新暂存时改变内容代。等待者不需要借用正在写盘的文件。
    pub(super) fn key(&self) -> Generation {
        *locked(&self.generation)
    }

    /// 初次运行和重启共用同一个支持持久化的重试预算。
    pub(super) fn with_retry(mut self, store: &Arc<Store>, saved: RetryState) -> io::Result<Self> {
        self.retry = store.retries(&self.generation, saved)?;
        Ok(self)
    }

    /// 重新打开的活动任务拥有原 ID，已确认范围来自恢复时完整读回。
    pub(super) fn recovered(record: Recovered, limits: &super::transport::rate_limit::GlobalLimiter) -> io::Result<Self> {
        let spec = record.spec.ok_or_else(|| io::Error::other("恢复任务没有下载请求"))?;
        let parallel_names = Target::anchor(&record.path).is_ok_and(|target| target.parallel_names());
        let limiter = limits.task(spec.bytes_per_second.unwrap_or(0));
        let task = Self::queued(record.key.task, spec, (record.location, limiter, parallel_names));
        // 任务尚未进入队列，此处可以安全地恢复原代和阶段。
        *locked(&task.generation) = record.key;
        {
            let mut state = locked(&task.state);
            state.phase = record.phase;
            state.error = recovered_pause(record.network_paused, record.error);
            state.restore_coverage(record.sequential_eof, record.ranges.as_ref());
        }
        // 目标校验在持久恢复里已经进行，发布时仍必须比较固定身份。
        *locked(&task.saved) = super::job::Saved::recovered(record.stage, record.ranges, record.sequential_eof)?;
        Ok(task)
    }

    /// 仅活动工人能推进传输阶段；阶段发布后才唤醒观察者。
    pub(super) fn entering(&self, next: Phase, journal: RunJournal<'_>) -> io::Result<()> {
        let mut state = locked(&self.state);
        if matches!(state.phase, Phase::Pausing | Phase::Cancelling) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        journal.phase(Change { phase: next, intent: None, error: None })?;
        state.phase = next;
        self.changed.notify_all();
        Ok(())
    }

    /// 调用前已同步文件。此处阶段和日志的提交点与 Pause/Cancel 共锁。
    /// 屏障之后失败保留发布意图，控制线程可读取相应诊断。
    pub(super) fn start_publication(&self, journal: RunJournal<'_>, synced: PreparedPublication) -> io::Result<()> {
        let mut state = locked(&self.state);
        if state.phase != Phase::Verifying {
            return Err(io::ErrorKind::Interrupted.into());
        }
        journal.begin_publication(synced)?;
        state.phase = Phase::Publishing;
        self.changed.notify_all();
        Ok(())
    }

    /// 只有整块写入并同步后才发布确认量。切代时显式重置。
    pub(super) fn record_coverage(&self, total: Option<u64>, confirmed: u64) {
        let mut state = locked(&self.state);
        if (state.total, state.confirmed_bytes, state.staged_bytes) == (total, confirmed, 0) {
            return;
        }
        state.total = total;
        state.confirmed_bytes = confirmed;
        state.staged_bytes = 0;
        locked(&self.meter).advance(Instant::now(), confirmed);
    }

    /// 传输计数只走这条路径。区间交付或丢弃时释放私有缓冲的在途字节。
    pub(super) fn traffic(&self, event: super::transport::TransferEvent) {
        use super::transport::TransferEvent;
        let mut state = locked(&self.state);
        match event {
            TransferEvent::Received { bytes, buffered } => {
                let mut meter = locked(&self.meter);
                meter.received(Instant::now(), bytes as u64);
                state.received_bytes = meter.total_received();
                if buffered {
                    state.in_flight_bytes = state.in_flight_bytes.saturating_add(bytes as u64);
                }
            }
            TransferEvent::Released { bytes } => state.in_flight_bytes = state.in_flight_bytes.saturating_sub(bytes as u64),
        }
    }

    // 写调用成功才增加磁盘计数；接收队列内的字节只属于网络侧。
    pub(super) fn wrote(&self, bytes: u64) {
        locked(&self.writes).received(Instant::now(), bytes);
    }

    pub(super) fn staged(&self, offset: u64) {
        let mut state = locked(&self.state);
        state.staged_bytes = offset;
        locked(&self.meter).advance(Instant::now(), offset);
    }

    // 取 RetryBudget 时已释放任务态锁，避免等待重试事务过程中妨碍状态转换。
    pub(super) fn snapshot(&self) -> TaskSnapshot {
        self.sample_snapshot(&locked(&self.state))
    }

    /// 在同一状态快照上填充速率；等待接口在收到稳定状态后不会跳至另一个阶段。
    fn sample_snapshot(&self, state: &TaskSnapshot) -> TaskSnapshot {
        let mut snapshot = state.clone();
        snapshot.retries_used = self.retry.used();
        let mut writes = locked(&self.writes);
        snapshot.written_bytes = writes.total_received();
        if snapshot.phase != Phase::Downloading {
            return snapshot;
        }
        let now = Instant::now();
        snapshot.apply_rates(locked(&self.meter).rates(now), writes.rates(now).0);
        snapshot
    }

    /// 已取消或已暂停的队列条目不能再打开连接。
    pub(super) fn start(&self) -> bool {
        let mut state = locked(&self.state);
        if state.phase != Phase::Queued {
            return false;
        }
        state.phase = Phase::Probing;
        state.error = None;
        self.changed.notify_all();
        true
    }

    /// 只有持有活动执行权的工人能登记下一次重试；已到达的用户意图优先。
    pub(super) fn defer(&self, reason: String) -> bool {
        let mut state = locked(&self.state);
        match state.phase {
            Phase::Probing | Phase::Downloading => {
                state.phase = Phase::Backoff;
                state.error = Some(Arc::new(DownloadError::Transport(reason)));
                self.changed.notify_all();
                true
            }
            _ => false,
        }
    }

    /// 过期计时器不得唤醒其间已经暂停或取消的任务。
    pub(super) fn retry_ready(&self) -> bool {
        let mut state = locked(&self.state);
        if state.phase != Phase::Backoff {
            return false;
        }
        state.phase = Phase::Queued;
        true
    }

    /// 等待调用阻塞在单一任务上；另一文件的失败不会唤醒成当前任务的完成。
    pub(super) fn settled(&self) -> TaskSnapshot {
        let guard = self.changed.wait_while(locked(&self.state), |s| !s.stable()).unwrap_or_else(std::sync::PoisonError::into_inner);
        self.sample_snapshot(&guard)
    }

    /// 先写完阶段和结果，最后才唤醒等待者。
    pub(super) fn finish(&self, result: Result<(u64, Integrity), DownloadError>, database: Option<&TransferJournal>) {
        let mut state = locked(&self.state);
        // 稳定回执只在所有网络线程退出后给出；同步失败等磁盘错误继续走失败路径。
        if matches!(state.phase, Phase::Paused | Phase::Cancelled) {
            return;
        }
        let stopped = matches!(&result, Err(DownloadError::Io(e)) if e.kind()==io::ErrorKind::Interrupted)
            || (state.phase == Phase::Cancelling && matches!(result, Err(DownloadError::NetworkPaused(_))));
        state.in_flight_bytes = 0;
        if let Some(phase) = state.phase.drained(stopped) {
            let durable = self.release_terminal(database, phase);
            state.settle_journal(phase, durable);
        } else if database.is_none() && (stopped || matches!(result, Err(DownloadError::Closed))) {
            // 宿主关闭的 Run 只在本进程静止，日志 保留重启后应继续的意图。
            state.phase = Phase::Paused;
            state.error = None;
        } else {
            self.finish_run(&mut state, (result, database));
        }
        self.release_finished_files(state.phase);
        self.changed.notify_all();
    }

    // 运行成功只在发布事务之后返回。此处维护运行期快照而不重复提交完成。
    fn finish_run(&self, state: &mut TaskSnapshot, result: (Result<(u64, Integrity), DownloadError>, Option<&TransferJournal>)) {
        match result {
            (Ok((length, integrity)), _) => {
                state.phase = Phase::Completed;
                state.total = Some(length);
                state.confirmed_bytes = length;
                state.integrity = Some(integrity);
            }
            (Err(DownloadError::NetworkPaused(reason)), Some(db)) => self.network_pause(state, db, reason),
            (Err(cause), database) => self.fail_run(state, (cause, database)),
        }
    }

    // 所有工人已退出。意图与暂停阶段在同一提交点落盘，保留目标所有权和分块账本。
    fn network_pause(&self, state: &mut TaskSnapshot, db: &TransferJournal, reason: String) {
        let durable = self.journal(db).phase(Change { phase: Phase::Paused, intent: Some(Intent::NetworkPause), error: Some(&reason) });
        state.error = Some(Arc::new(DownloadError::NetworkPaused(reason)));
        state.settle_journal(Phase::Paused, durable);
    }

    // 失败诊断来自传输错误的脱敏显示。日志 写失败本身也可观察。
    fn fail_run(&self, state: &mut TaskSnapshot, failure: (DownloadError, Option<&TransferJournal>)) {
        let (cause, database) = failure;
        // 改名结果不确定时，保留 Publishing 和阶段占用以便离线对账。
        if state.phase != Phase::Publishing {
            state.phase = Phase::Failed;
            if let Err(error) = self.record_failed(database, &cause) {
                // 日志没有确认释放占用时，后继任务不能继承此名字的写权。
                state.phase = Phase::RecoveryConflict;
                state.error = Some(Arc::new(DownloadError::Io(error)));
                return;
            }
        }
        state.error = Some(Arc::new(cause));
    }

    /// 仅在已经排空的终态释放文件句柄和区间内存；磁盘上的保留数据仍可核查。
    fn release_finished_files(&self, phase: Phase) {
        if matches!(phase, Phase::Completed | Phase::Cancelled | Phase::Failed | Phase::RecoveryConflict) {
            *locked(&self.saved) = Default::default();
        }
    }

    fn record_failed(&self, database: Option<&TransferJournal>, cause: &DownloadError) -> io::Result<()> {
        let Some(db) = database else {
            // 正常关闭留下当前用户意图，待重启恢复余量。
            return Ok(());
        };
        let reason = cause.to_string();
        self.journal(db).phase(Change { phase: Phase::Failed, intent: None, error: Some(&reason) })
    }

    // 工作排空才记录 Pause / Cancel 的稳定阶段；它们由不同意图驱动。
    fn release_terminal(&self, database: Option<&TransferJournal>, phase: Phase) -> io::Result<()> {
        let Some(db) = database else {
            return Ok(());
        };
        if phase == Phase::Paused {
            return self.journal(db).phase(Change { phase, intent: None, error: None });
        }
        db.release(self.key(), phase)
    }
}

fn recovered_pause(paused: bool, detail: Option<String>) -> Option<Arc<DownloadError>> {
    if !paused {
        return None;
    }
    // 旧账本只有暂停意图；没有证据时不推测失败环节或重试次数。
    let reason = detail.unwrap_or_else(|| "网络异常，已暂停".into());
    Some(Arc::new(DownloadError::NetworkPaused(reason)))
}

impl Task {
    /// 返回值的布尔位只在真正需要再次入队时成立。
    pub(super) fn control(&self, command: Command, store: &TransferJournal) -> Result<(TaskSnapshot, bool), DownloadError> {
        let mut state = locked(&self.state);
        let previous = state.phase;
        let next = previous.after(command)?;
        let acknowledge = matches!(command, Command::AckNetworkPause | Command::Resume)
            && previous == Phase::Paused
            && matches!(state.error.as_deref(), Some(DownloadError::NetworkPaused(_)));
        if previous == next && !acknowledge {
            return Ok((self.sample_snapshot(&state), false));
        }
        if acknowledge {
            self.retry.begin_round(store.reset_network_retry(self.key())?);
        }
        let intent = match command {
            Command::Pause | Command::AckNetworkPause => Intent::Pause,
            Command::Resume => Intent::Run,
            Command::Cancel => Intent::Cancel,
        };
        self.journal(store).phase(Change { phase: next, intent: Some(intent), error: None })?;
        self.release_finished_files(next);
        state.phase = next;
        state.error = None;
        self.changed.notify_all();
        Ok((self.sample_snapshot(&state), next == Phase::Queued && previous == Phase::Paused))
    }

    /// 网络停止点可无阻塞检查用户意图；最终暂停快照等到所有 scoped 工人确实退出。
    pub(super) fn interrupted(&self) -> bool {
        matches!(locked(&self.state).phase, Phase::Pausing | Phase::Cancelling)
    }
}
