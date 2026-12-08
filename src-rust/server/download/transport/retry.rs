//! 按来源及传输单元记账，以整个任务共享的限额约束异常后派发次数。

use super::super::recovery::RetryState;
use super::source::Selection;
use super::{Stop, TransferError, check_stop, network_error::NetworkError, resolver::DnsFailure};
use std::{
    collections::HashMap,
    fmt, io,
    sync::{Mutex, MutexGuard},
    thread,
    time::{Duration, Instant},
};

/// 整个任务共享失败预算，不因计算机上的并发连接多而增加。
pub(super) const TASK_RETRIES: u8 = 12;
/// 每个初次请求最多得到三次后续机会。
pub(super) const UNIT_RETRIES: u8 = 3;
const STOP_PERIOD: Duration = Duration::from_millis(20);
/// 长退避交给文件队列，避免单连接占用当前配额太久。
const INLINE_LIMIT: Duration = Duration::from_secs(30);

/// 键只含来源的序号和范围偏移。成功的健康块不占失败预算或账本空间。
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum Unit {
    Probe,
    Stream,
    Block(u64),
}

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
/// 来源索引在一次任务生命周期内稳定，镜像不能共用过去的截止时间。
pub(super) struct RetryKey {
    pub(super) source: usize,
    pub(super) unit: Unit,
}

/// 整个工人组可以交还槽位。外层调度器按单调时间唤醒同一个任务。
#[derive(Debug)]
pub(in super::super) struct RetryWait {
    pub(in super::super) until: Instant,
    pub(in super::super) cause: Option<Box<TransferError>>,
}

/// 保留本次失败原因，但之前已经登记的延时无需重复提供同一错误。
impl fmt::Display for RetryWait {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.cause {
            Some(cause) => write!(f, "下载进入退避（{cause}）"),
            None => f.write_str("等待来源或失败单元的重试期限"),
        }
    }
}

#[derive(Clone, Default)]
/// 只有失败过的单元及有冷却约束的源进入账本。
pub(super) struct State {
    pub(super) used: u8,
    pub(super) exhausted: Option<String>,
    pub(super) pending: HashMap<RetryKey, Pending>,
    pub(super) cooldown: HashMap<usize, Cooldown>,
}

impl State {
    fn observed_retries(&self, key: RetryKey) -> u8 {
        let pending = self.pending.get(&key);
        pending.map_or(0, |unit| unit.observed_retries)
    }
}

/// 极大的 HTTP 延时无法放入单调时钟时，该源不再自动获得派工。
#[derive(Clone, Copy)]
pub(super) enum Cooldown {
    Until(Instant),
    Exhausted,
}

#[derive(Clone)]
pub(super) struct Pending {
    pub(super) retries: u8,
    // 派发授权可能因崩溃而失去回执；只把确实返回临时错误的重试计入诊断。
    pub(super) observed_retries: u8,
    pub(super) until: Instant,
    pub(super) authorization: Authorization,
}

/// 只有本进程实际派出的请求允许通过协作停机撤回。崩溃留存的派发不能被新暂停清除。
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Authorization {
    Scheduled,
    Active,
    Recovered,
}

impl Authorization {
    pub(super) fn issued(self) -> bool {
        self != Self::Scheduled
    }
}

/// Task 持有该对象，不能在复用暂存、排队或网络重试时新建空预算。
type Persist = dyn Fn(&RetryState) -> io::Result<()> + Send + Sync;

pub(in super::super) struct RetryBudget {
    state: Mutex<State>,
    pub(super) selection: Selection,
    persist: Option<Box<Persist>>,
    diagnostic: Option<super::retry_log::Attempt>,
}

impl fmt::Debug for RetryBudget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryBudget").field("used", &self.used()).finish()
    }
}

impl Default for RetryBudget {
    fn default() -> Self {
        Self::new(0)
    }
}

impl RetryBudget {
    /// 保存的是已安排的自动重试，暂停后继续不得给同一任务重新分配预算。
    pub(in super::super) fn new(used: u8) -> Self {
        Self {
            state: Mutex::new(State { used: used.min(TASK_RETRIES), ..State::default() }),
            selection: Selection::default(),
            persist: None,
            diagnostic: None,
        }
    }

    pub(in super::super) fn persisted(
        snapshot: RetryState,
        persist: impl Fn(&RetryState) -> io::Result<()> + Send + Sync + 'static,
    ) -> io::Result<Self> {
        let (state, selection) = State::restored(snapshot)?;
        Ok(Self { state: Mutex::new(state), selection, persist: Some(Box::new(persist)), diagnostic: None })
    }

    pub(in super::super) fn identify(mut self, parent: i64, transfer: i64) -> Self {
        self.diagnostic = Some(super::retry_log::Attempt { parent, transfer });
        self
    }

    /// 读取已登记的预算消耗，可供任务状态持久化。
    pub(in super::super) fn used(&self) -> u8 {
        self.state().used
    }

    /// 工人已排空、该轮预算已落盘；沿用活动源，首个请求仍能使用原文件的 Range。
    pub(in super::super) fn begin_round(&self, first: usize) {
        let mut budget = self.state();
        let mut selected = self.selection.state();
        budget.used = 0;
        budget.exhausted = None;
        budget.pending.clear();
        budget.cooldown.retain(|_, cooldown| matches!(cooldown, Cooldown::Until(_)));
        *selected = super::source::State { first, index: first, failures: Vec::new() };
    }

    // 锁内只更新计数和截止时间，不执行网络请求或等待。
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// 切换源同样是一次有界的自动调度，不可绕开该任务的总预算。
    pub(super) fn consume_switch(&self, failure: &TransferError, index: usize) -> Result<bool, TransferError> {
        let mut state = self.state();
        if state.used >= TASK_RETRIES {
            return Ok(false);
        }
        let mut selected = self.selection.state();
        let mut next = selected.clone();
        next.record(failure);
        next.index = index;
        let mut updated = state.clone();
        updated.used += 1;
        updated.exhausted = None;
        updated.pending.retain(|key, _| key.source != selected.index);
        // 消耗预算和选择后继源在同一份日志提交，避免重启后重打已失败的源。
        self.save(&updated, &next)?;
        *state = updated;
        *selected = next;
        Ok(true)
    }

    /// 没有健康同组网络工作时，交给任务调度器等待。
    pub(super) fn once<T>(
        &self,
        key: RetryKey,
        stop: &Stop<'_>,
        attempt: impl FnOnce() -> Result<T, TransferError>,
    ) -> Result<T, TransferError> {
        check_stop(stop)?;
        self.authorize(key)?;
        check_stop(stop)?;
        let started = Instant::now();
        match attempt() {
            Ok(output) => {
                // 探测结果已经完整。数据尝试则等调用方真实检查点确认。
                if matches!(key.unit, Unit::Probe) {
                    self.confirm(key)?;
                }
                Ok(output)
            }
            Err(error) => Err(self.failed(key, error, started)),
        }
    }

    /// 分段单元可以独立稍候重试，其他连接继续工作。很长的等待交还任务槽。
    pub(super) fn block<T>(
        &self,
        key: RetryKey,
        stop: &Stop<'_>,
        mut attempt: impl FnMut() -> Result<T, TransferError>,
    ) -> Result<T, TransferError> {
        loop {
            let outcome = self.once(key, stop, &mut attempt);
            let Err(TransferError::Backoff(ref waiting)) = outcome else {
                return outcome;
            };
            let remaining = waiting.until.saturating_duration_since(Instant::now());
            if remaining > INLINE_LIMIT {
                return outcome;
            }
            wait_until(waiting.until, stop)?;
        }
    }

    /// 这里只查资格；真正出发前在同一把锁内再次检查并保存授权。
    pub(super) fn ready(&self, key: RetryKey) -> Result<(), TransferError> {
        self.state().ready(key, Instant::now())
    }

    pub(super) fn has_pending(&self, key: RetryKey) -> bool {
        self.state().pending.contains_key(&key)
    }

    fn authorize(&self, key: RetryKey) -> Result<(), TransferError> {
        self.update(|next| next.authorize(key, Instant::now()))
    }

    /// 文件块由接收者先提交检查点。失败的 日志 提交不能释放请求的授权记录。
    pub(super) fn confirm(&self, key: RetryKey) -> Result<(), TransferError> {
        if !self.state().pending.contains_key(&key) {
            return Ok(());
        }
        self.update(|next| {
            let _completed = next.pending.remove(&key);
            Ok(())
        })
    }

    /// 独立于传输返回，必须在顺序完整 EOF 持久化后调用。
    pub(in super::super) fn confirm_eof(&self) -> Result<(), TransferError> {
        self.update(|next| {
            // 完整 EOF 已证明无需重发，包括上次在块提交和清除授权之间崩溃的区间。
            next.pending.clear();
            Ok(())
        })
    }

    /// 已排空的暂停、取消和正常关停可以撤销本进程的派发标志，不退回已经预约的重试次数。
    pub(in super::super) fn interrupt(&self) -> Result<(), TransferError> {
        let mut current = self.state();
        if !current.pending.values().any(|unit| unit.authorization == Authorization::Active) {
            return Ok(());
        }
        let mut next = current.clone();
        next.interrupt_active();
        self.commit_update(&mut current, next)
    }

    fn update<T>(&self, edit: impl FnOnce(&mut State) -> Result<T, TransferError>) -> Result<T, TransferError> {
        let mut current = self.state();
        let mut next = current.clone();
        let result = edit(&mut next)?;
        self.commit_update(&mut current, next)?;
        Ok(result)
    }

    fn save(&self, updated: &State, selected: &super::source::State) -> Result<(), TransferError> {
        if let Some(persist) = &self.persist {
            let snapshot = updated.durable(selected).map_err(TransferError::Write)?;
            persist(&snapshot).map_err(TransferError::Write)?;
        }
        Ok(())
    }

    fn commit_update(&self, current: &mut State, updated: State) -> Result<(), TransferError> {
        // 有界字节传输继续在工作线程上运行；
        // 此处只在持久事务成功后更新共享预算。
        self.save(&updated, &self.selection.state())?;
        *current = updated;
        Ok(())
    }

    fn report_permanent(&self, key: RetryKey, error: &TransferError, started: Instant) {
        if let Some(attempt) = self.diagnostic
            && !error.interrupted()
        {
            let count = self.state().observed_retries(key);
            attempt.report(key, (error, started), (count, None));
        }
    }

    /// 非网络故障和永久错误直接回给调用方，不修改预算。
    fn failed(&self, key: RetryKey, error: TransferError, started: Instant) -> TransferError {
        if !temporary(&error) {
            self.report_permanent(key, &error, started);
            return error;
        }
        let recorded = self.record_retry(key, &error);
        if let (Some(attempt), Ok((outcome, count))) = (self.diagnostic, &recorded) {
            attempt.report(key, (&error, started), (*count, outcome.as_ref().ok().copied()));
        }
        let recorded = recorded.map(|(outcome, _)| outcome);
        match recorded {
            Ok(Ok(until)) => TransferError::Backoff(RetryWait { until, cause: Some(Box::new(error)) }),
            Ok(Err(error)) | Err(error) => error,
        }
    }

    fn record_retry(&self, key: RetryKey, error: &TransferError) -> Result<(Result<Instant, TransferError>, u8), TransferError> {
        self.update(|updated| {
            let result = updated.record(key, error);
            let count = updated.observed_retries(key);
            Ok((result, count))
        })
    }
}

/// 只接受可逆的传输失败。验证器冲突和本地写失败不会进入此流程。
pub(super) fn temporary(error: &TransferError) -> bool {
    match error {
        TransferError::Http(error) => error.temporary(),
        TransferError::Network(error) => temporary_network(error),
        _ => false,
    }
}

fn temporary_network(error: &NetworkError) -> bool {
    // NSS 无法区分域名不存在和临时解析失败，因此没地址时也只作有限重试。
    match error {
        NetworkError::Timeout(_) | NetworkError::Dns(DnsFailure::NoAddress) => true,
        // getent 的用法错误（1、3）重试无效；意外退出和信号终止沿用任务的有限预算。
        NetworkError::Dns(DnsFailure::HelperExit(status)) => !matches!(status.code(), Some(1 | 3)),
        NetworkError::Io(_, reason) => crate::server::http::temporary_socket(*reason),
        _ => false,
    }
}

/// 易中断的短间隔等待只用于已有活动的并行 Range 批次。
fn wait_until(until: Instant, stop: &Stop<'_>) -> Result<(), TransferError> {
    loop {
        check_stop(stop)?;
        let remaining = until.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Ok(());
        }
        // 本地退避独立于 HTTP I/O 时钟，协作停止无需等完整退避。
        thread::sleep(remaining.min(STOP_PERIOD));
    }
}
