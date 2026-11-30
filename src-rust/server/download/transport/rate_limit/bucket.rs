//! 令牌按十亿分之一字节保存，单调时间推进时不会舍弃不足一字节的补充。

use super::super::BUFFER_BYTES;
use std::time::{Duration, Instant};

const BYTE: u128 = 1_000_000_000;

/// 数值始终钳制到突发容量。即使配置或时间很大，也不会换算出环绕的额度。
pub(super) struct Bucket {
    rate: u64,
    burst: u128,
    credit: u128,
    quantum: u128,
    updated: Instant,
}

impl Bucket {
    pub(super) fn new(rate: u64, now: Instant) -> Self {
        let burst_bytes = rate.div_ceil(4).clamp(1, BUFFER_BYTES as u64);
        let burst = u128::from(burst_bytes) * BYTE;
        // 高速链路无需每积累一个字节就唤醒等待线程。低至 1 B/s 仍能前进。
        let quantum = u128::from(rate.div_ceil(1000).clamp(1, 1024)) * BYTE;
        Self { rate, burst, credit: burst, quantum, updated: now }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.updated).as_nanos();
        let added = elapsed.saturating_mul(u128::from(self.rate));
        // 不能积压超过一次突发的令牌，即使任务暂停很久或时间跨越很大。
        self.credit = self.credit.saturating_add(added).min(self.burst);
        self.updated = now;
    }

    /// 不限速的一层省略扣减，但仍尊重另一层的突发上限。
    pub(super) fn available(&mut self, now: Instant) -> usize {
        if self.rate == 0 {
            return usize::MAX;
        }
        self.refill(now);
        if self.credit < self.quantum {
            return 0;
        }
        (self.credit / BYTE) as usize
    }

    pub(super) fn use_bytes(&mut self, amount: usize) {
        if self.rate != 0 {
            self.credit -= amount as u128 * BYTE;
        }
    }

    /// 到下一个可发放额度的时间，向上取整以免重复在零额度时唤醒。
    pub(super) fn delay(&mut self, now: Instant) -> Duration {
        if self.rate == 0 {
            return Duration::ZERO;
        }
        self.refill(now);
        let required = self.quantum.saturating_sub(self.credit);
        Duration::from_nanos(required.div_ceil(u128::from(self.rate)) as u64)
    }
}
