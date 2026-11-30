//! 在 UTC 持久截止与本进程单调时钟之间换算。日志代码不接受 Instant。

use super::super::recovery::{RetryState, RetryUnit, SourceCooldown, SourceFailure, UnitRetry};
use super::retry::{Authorization, Cooldown, Pending, RetryKey, State, TASK_RETRIES, UNIT_RETRIES, Unit};
use super::source::{Failure, Selection, State as Sources};
use std::io;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

// 一个快照只使用同一次进程时钟和墙钟采样，避免各个来源使用不同的换算基点。
struct Clock {
    wall: Duration,
    monotonic: Instant,
}

impl Clock {
    // 系统时钟无有效纪元时保留错误，不给持久状态填入已经过期的默认截止。
    fn now() -> io::Result<Self> {
        // 先采单调时间。线程被抢占时，换算未来截止最多延后，不会提前打源。
        let monotonic = Instant::now();
        let wall = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        Ok(Self { wall, monotonic })
    }

    fn durable(&self, deadline: Instant) -> io::Result<i64> {
        // 未来按毫秒向上取整，过期按过去的差值向下取整，不把旧派发续成新退避。
        let millis = if deadline > self.monotonic {
            let remains = deadline.duration_since(self.monotonic);
            let total = self.wall.checked_add(remains).ok_or_else(overflow)?;
            total.as_nanos().div_ceil(1_000_000)
        } else {
            let elapsed = self.monotonic.duration_since(deadline);
            self.wall.saturating_sub(elapsed).as_nanos() / 1_000_000
        };
        i64::try_from(millis).map_err(|_| overflow())
    }

    // 过期时间映射到当前 Instant，使正常调度器立即有资格派工。
    fn restore(&self, millis: i64) -> io::Result<Instant> {
        let utc = u64::try_from(millis).map_err(|_| overflow())?;
        let delay = Duration::from_millis(utc).saturating_sub(self.wall);
        self.monotonic.checked_add(delay).ok_or_else(overflow)
    }
}

// 保存极远截止时间失败后，调用者保留旧预算并中止发起下一次网络请求。
fn overflow() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "源重试截止时间或序号超出范围")
}

impl State {
    /// 此方法在 RetryBudget 锁内调用，单元计数和来源选择属于同一状态。
    pub(super) fn durable(&self, selected: &Sources) -> io::Result<RetryState> {
        let clock = Clock::now()?;
        let units = self.pending.iter().map(|(key, pending)| save_unit(&clock, key, pending));
        // None 被持久层解释为无法安排的源冷却，重启也不能提前访问。
        let sources = self.cooldown.iter().map(|(&source, &until)| {
            let utc_ms = match until {
                Cooldown::Until(deadline) => Some(clock.durable(deadline)?),
                Cooldown::Exhausted => None,
            };
            Ok(SourceCooldown { source: ordinal(source)?, utc_ms })
        });
        Ok(RetryState {
            used: self.used,
            exhausted: self.exhausted.is_some(),
            exhaustion_reason: self.exhausted.clone(),
            first_source: ordinal(selected.first)?,
            active_source: ordinal(selected.index)?,
            failures: save_failures(&selected.failures)?,
            units: units.collect::<io::Result<_>>()?,
            sources: sources.collect::<io::Result<_>>()?,
        })
    }

    /// 已过期的 deadline 允许立即尝试，但之前消耗的单元次数照常保留。
    /// 日志提供 UTC 截止后，网络线程运行期仍只比较单调时钟。
    pub(super) fn restored(state: RetryState) -> io::Result<(Self, Selection)> {
        if state.used > TASK_RETRIES {
            return Err(overflow());
        }
        let clock = Clock::now()?;
        let units = state.units.into_iter().map(|unit| load_unit(&clock, unit));
        let sources = state.sources.into_iter().map(|row| load_source(&clock, row));
        // 源 ID 由调用者固定列表中的序号定义，地址本身可能曾发生重定向。
        let selected = Sources {
            first: usize::try_from(state.first_source).map_err(|_| overflow())?,
            index: usize::try_from(state.active_source).map_err(|_| overflow())?,
            failures: load_failures(state.failures)?,
        };
        let budget = Self {
            used: state.used,
            exhausted: exhaustion_reason(state.exhausted, state.exhaustion_reason),
            pending: units.collect::<io::Result<_>>()?,
            cooldown: sources.collect::<io::Result<_>>()?,
        };
        Ok((budget, Selection::restored(selected)))
    }
}

// 旧版预算只记录是否耗尽，不能从其他来源或尚未派发的预约还原具体原因。
fn exhaustion_reason(exhausted: bool, detail: Option<String>) -> Option<String> {
    if !exhausted {
        return None;
    }
    Some(detail.unwrap_or_else(|| "当前来源的自动重试机会已耗尽".into()))
}

// 无法安排的历史 Retry-After 保留为 Exhausted，等同于该源本次任务失效。
fn load_source(clock: &Clock, row: SourceCooldown) -> io::Result<(usize, Cooldown)> {
    let source = usize::try_from(row.source).map_err(|_| overflow())?;
    let until = row.utc_ms.map(|due| clock.restore(due)).transpose()?;
    let cooldown = until.map_or(Cooldown::Exhausted, Cooldown::Until);
    Ok((source, cooldown))
}

// 所有序号从非负 Rust usize 转成日志整数，同一任务内不会重用。
fn ordinal(source: usize) -> io::Result<i64> {
    i64::try_from(source).map_err(|_| overflow())
}

// 失败说明由传输层提前脱敏，不作为网络请求参数。
fn save_failures(failures: &[Failure]) -> io::Result<Vec<SourceFailure>> {
    failures
        .iter()
        .map(|item| Ok(SourceFailure { source: ordinal(item.ordinal)?, detail: item.detail.clone(), recoverable: item.recoverable }))
        .collect()
}

// 在源耗尽时重建依序的诊断，而不是重试已经确定失败的镜像。
fn load_failures(failures: Vec<SourceFailure>) -> io::Result<Vec<Failure>> {
    failures
        .into_iter()
        .map(|item| {
            Ok(Failure {
                ordinal: usize::try_from(item.source).map_err(|_| overflow())?,
                detail: item.detail,
                recoverable: item.recoverable,
            })
        })
        .collect()
}

// 只转换经验证的单元边界，异常偏移在存入 日志 前被拒绝。
fn save_unit(clock: &Clock, key: &RetryKey, pending: &Pending) -> io::Result<UnitRetry> {
    Ok(UnitRetry {
        source: ordinal(key.source)?,
        unit: store_unit(key.unit)?,
        attempts: pending.retries,
        observed_retries: pending.observed_retries,
        issued: pending.authorization.issued(),
        utc_ms: clock.durable(pending.until)?,
    })
}

fn store_unit(unit: Unit) -> io::Result<RetryUnit> {
    Ok(match unit {
        Unit::Probe => RetryUnit::Probe,
        Unit::Stream => RetryUnit::Stream,
        Unit::Block(offset) => RetryUnit::Block(i64::try_from(offset).map_err(|_| overflow())?),
    })
}

// 状态仅表示同一任务中已经消耗的尝试及该单元的最早派发时刻。
fn load_unit(clock: &Clock, row: UnitRetry) -> io::Result<(RetryKey, Pending)> {
    if row.attempts > UNIT_RETRIES || (!row.issued && row.attempts == 0) {
        return Err(overflow());
    }
    let key = RetryKey { source: usize::try_from(row.source).map_err(|_| overflow())?, unit: restore_unit(row.unit)? };
    let until = clock.restore(row.utc_ms)?;
    Ok((
        key,
        Pending {
            retries: row.attempts,
            observed_retries: row.observed_retries,
            until,
            authorization: if row.issued { Authorization::Recovered } else { Authorization::Scheduled },
        },
    ))
}

fn restore_unit(unit: RetryUnit) -> io::Result<Unit> {
    Ok(match unit {
        RetryUnit::Probe => Unit::Probe,
        RetryUnit::Stream => Unit::Stream,
        RetryUnit::Block(offset) => Unit::Block(u64::try_from(offset).map_err(|_| overflow())?),
    })
}
