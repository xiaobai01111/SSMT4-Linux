//! 维护持久请求授权。墙钟恢复来的旧授权只能以新预算再次派发。

use super::{
    TransferError,
    retry::{Authorization, Cooldown, Pending, RetryKey, RetryWait, State, TASK_RETRIES, UNIT_RETRIES},
};
use std::{
    io,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

impl State {
    /// 单元与来源同时有截止时间时，较晚的期限优先。
    pub(super) fn ready(&self, key: RetryKey, now: Instant) -> Result<(), TransferError> {
        if let Some(reason) = &self.exhausted {
            return Err(TransferError::Exhausted(reason.clone()));
        }
        let unit = self.pending.get(&key).map(|pending| pending.until);
        let source = self.earliest(key.source).ok_or_else(|| TransferError::Exhausted("当前来源无法安排下一次重试".into()))?;
        let until = unit.max(source);
        if let Some(until) = until.filter(|until| *until > now) {
            return Err(TransferError::Backoff(RetryWait { until, cause: None }));
        }
        Ok(())
    }

    /// 调用者在保存状态后才能真正开始网络请求。
    pub(super) fn authorize(&mut self, key: RetryKey, now: Instant) -> Result<(), TransferError> {
        self.ready(key, now)?;
        let pending = self.pending.entry(key).or_insert(Pending {
            retries: 0,
            observed_retries: 0,
            until: now,
            authorization: Authorization::Scheduled,
        });
        // 预约的重试已扣费，崩溃前已出发但未确认的请求要再扣一次才可重发。
        match pending.authorization {
            Authorization::Recovered => pending.reissue(&mut self.used)?,
            Authorization::Active => {
                return Err(TransferError::Worker(io::Error::other("网络单元仍有未确认的派发")));
            }
            Authorization::Scheduled => {}
        }
        pending.authorization = Authorization::Active;
        Ok(())
    }

    /// 撤销本进程真正取得的授权；未执行的预约和上一进程的崩溃证据保持原样。
    pub(super) fn interrupt_active(&mut self) {
        // 没有付费的首发可移除；付过费的取消还保留原序号和截止。
        self.pending.retain(|_, pending| {
            if pending.authorization != Authorization::Active {
                return true;
            }
            pending.authorization = Authorization::Scheduled;
            pending.retries > 0
        });
    }
}

impl Pending {
    /// 崩溃时可能已发出，重放必须重新消耗任务余额和本单元余额。
    fn reissue(&mut self, used: &mut u8) -> Result<(), TransferError> {
        if self.retries >= UNIT_RETRIES || *used >= TASK_RETRIES {
            return Err(TransferError::Protocol("异常退出后该单元的自动重试次数已耗尽"));
        }
        self.retries += 1;
        *used += 1;
        Ok(())
    }
}

impl State {
    /// 已观察到一次可重试失败，保留原种类及最早再次派发时刻。
    pub(super) fn record(&mut self, key: RetryKey, error: &TransferError) -> Result<Instant, TransferError> {
        if let Some(reason) = &self.exhausted {
            return Err(TransferError::Exhausted(reason.clone()));
        }
        let now = Instant::now();
        let source = self.record_source(key.source, error, now);
        let Some(pending) = self.pending.get_mut(&key) else {
            return Err(TransferError::Worker(io::Error::other("失败回执没有已授权的单元")));
        };
        pending.observed_retries += u8::from(pending.retries != 0);
        // 可能是首次请求即遇到不可调度的 Retry-After；不能用额度上限冒充实际重试数。
        let Some(source) = source.filter(|_| pending.retries < UNIT_RETRIES && self.used < TASK_RETRIES) else {
            let reason = format!("{error}（已确认重试 {} 次）", pending.observed_retries);
            self.exhausted = Some(reason.clone());
            return Err(TransferError::Exhausted(reason));
        };
        // 同一单元只有一个合法领取。总重试数及该单位尝试序号在同一锁内更新。
        let local = now + delay(pending.retries, self.used);
        pending.until = source.map_or(local, |earliest| earliest.max(local));
        pending.retries += 1;
        // 调度器尚未发出这次已预约的请求，不再为正常等待扣第二次额度。
        pending.authorization = Authorization::Scheduled;
        self.used += 1;
        Ok(pending.until)
    }

    /// 指定延时无法表示时封闭该源。随后到达的其他连接也不能立即请求它。
    fn record_source(&mut self, source: usize, error: &TransferError, now: Instant) -> Option<Option<Instant>> {
        if let TransferError::Http(http) = error
            && let Some(delay) = http.source_delay()
        {
            self.merge_cooldown(source, Cooldown::after(now, delay));
        }
        self.earliest(source)
    }

    /// 同一源同时拒绝多个段时，保留服务端给出的最晚时间。
    fn merge_cooldown(&mut self, source: usize, next: Cooldown) {
        self.cooldown.entry(source).and_modify(|current| current.extend(next)).or_insert(next);
    }

    /// 新工人可能早已领取块，真正向源发请求之前仍必须检查冷却。
    fn earliest(&self, source: usize) -> Option<Option<Instant>> {
        let Some(cooldown) = self.cooldown.get(&source) else {
            return Some(None);
        };
        match cooldown {
            Cooldown::Until(deadline) => Some(Some(*deadline)),
            Cooldown::Exhausted => None,
        }
    }
}

impl Cooldown {
    // 延时既要能放进 Instant，也要能以有符号 UTC 毫秒落盘；超出任一上限都不提前打源。
    fn after(now: Instant, delay: Duration) -> Self {
        let epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let durable = epoch.checked_add(delay).is_some_and(|due| due.as_millis() < i64::MAX as u128);
        match now.checked_add(delay) {
            Some(deadline) if durable => Self::Until(deadline),
            _ => Self::Exhausted,
        }
    }

    /// 可表示的晚期限仍不能解除一个已经不可调度的冷却。
    fn extend(&mut self, next: Self) {
        *self = match (*self, next) {
            (Self::Until(left), Self::Until(right)) => Self::Until(left.max(right)),
            _ => Self::Exhausted,
        };
    }
}

fn delay(attempt: u8, used: u8) -> Duration {
    // 次数最多 3，确定性抖动让多条连接错开，并保证不超过指数上限。
    let cap_millis = 1000u64 << attempt;
    let jitter = ((u64::from(used) * 73 + 29) % 101) * (cap_millis / 8) / 100;
    Duration::from_millis(cap_millis - jitter)
}
