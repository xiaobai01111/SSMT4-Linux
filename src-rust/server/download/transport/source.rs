//! 来源失败以后按调用方顺序切换，只有可信分块可以携带到不同资源地址。

use super::{Run, Sink, TransferError, check_stop, client};
use std::{
    fmt,
    sync::{Mutex, MutexGuard},
    time::{Duration, Instant},
};

/// 与任务（而非执行线程或当前暂存）同寿命，排队后继续使用失败记录与当前源。
#[derive(Default)]
pub(super) struct Selection(Mutex<State>);

/// 只存发生过失败的来源。已过的源不会在同一任务内重新获得首发机会。
#[derive(Clone, Default)]
pub(super) struct State {
    pub(super) index: usize,
    pub(super) first: usize,
    pub(super) failures: Vec<Failure>,
}

/// 日志只需要稳定序号和脱敏原因，不保留原始源或签名查询。
#[derive(Clone)]
pub(in super::super) struct Failure {
    pub(super) ordinal: usize,
    pub(super) detail: String,
    pub(super) recoverable: bool,
}

impl fmt::Debug for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "来源 {}：{}", self.ordinal + 1, self.detail)
    }
}

impl Selection {
    /// 按持久的活动源和失败列表重建，不从第一个链接重新开始。
    pub(super) fn restored(state: State) -> Self {
        Self(Mutex::new(state))
    }

    /// 锁内只访问选源账本，不执行网络、暂存或退避等待。
    pub(super) fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(super) fn current(&self) -> usize {
        self.state().index
    }

    /// 新代建立或可信块可复用后，才将当前源推进到下一个。
    fn exhausted(&self, failure: TransferError) -> TransferError {
        let mut state = self.state();
        state.record(&failure);
        TransferError::SourcesExhausted(std::mem::take(&mut state.failures))
    }
}

impl State {
    /// 错误由网络层先前分类和脱敏，可转为可显示文字。
    pub(super) fn record(&mut self, failure: &TransferError) {
        self.failures.push(Failure { ordinal: self.index, detail: failure.to_string(), recoverable: failure.recoverable() });
    }
}

/// 当前源进度由任务持有。自动重排先返回退避，其余可更换来源的失败在此处理。
pub(super) fn transfer(run: Run<'_>, sources: &[String], sink: &mut dyn Sink) -> Result<u64, TransferError> {
    let selection = &run.retry.selection;
    loop {
        check_stop(run.stop)?;
        let index = selection.current();
        let raw = sources.get(index).ok_or(TransferError::InvalidUrl)?;
        let attempt = client::parse_source(raw).and_then(|url| run.with_source(index).transfer(url, sink));
        let Err(failure) = attempt else {
            return attempt;
        };
        next_source(&run, (index, sources.len(), failure), sink)?;
    }
}

/// 选源必须同时满足任务总预算和接收端的写权转换要求。
fn next_source(run: &Run<'_>, attempt: (usize, usize, TransferError), sink: &mut dyn Sink) -> Result<(), TransferError> {
    let (index, count, failure) = attempt;
    let next = if index + 1 == count { 0 } else { index + 1 };
    // 手动继续从原断点的镜像起步；按原表顺序绕一圈，不在同一轮重复请求失效源。
    let alternate = next != run.retry.selection.state().first;
    if terminal(&failure, alternate) || count == 1 {
        return Err(failure);
    }
    let selection = &run.retry.selection;
    if !alternate || !run.retry.consume_switch(&failure, next)? {
        return Err(selection.exhausted(failure));
    }
    prepare_next(run, sink)?;
    Ok(())
}

/// 任务停止、本地磁盘错误和短时期的重试等待并不表示镜像失效。
fn terminal(error: &TransferError, alternate: bool) -> bool {
    match error {
        TransferError::Stopped | TransferError::Write(_) | TransferError::Worker(_) => true,
        TransferError::Backoff(wait) => !alternate || wait.until.saturating_duration_since(Instant::now()) <= Duration::from_secs(30),
        _ => false,
    }
}

/// 此调用在旧工人全部退出后执行，并再次检查任务控制状态。
fn prepare_next(run: &Run<'_>, sink: &mut dyn Sink) -> Result<(), TransferError> {
    check_stop(run.stop)?;
    // 无可信清单不得沿用既有暂存。即使镜像声称 ETag 和长度相同，也必须换代。
    if run.manifest.is_none() || sink.resume().is_none() {
        sink.restart().map_err(TransferError::Write)?;
    }
    Ok(())
}
