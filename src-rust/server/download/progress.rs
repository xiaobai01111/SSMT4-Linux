//! 收到的正文包含探测与重传。有效进展只取本代已经写入或确认的逻辑区间。

use super::{DownloadError, Integrity, Phase, TaskId};
use std::collections::VecDeque;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 下载结果随快照返回。只有成功发布后才提供完整性结论。
#[derive(Clone, Debug)]
pub struct TaskSnapshot {
    pub id: TaskId,
    pub phase: Phase,
    pub total: Option<u64>,
    /// 只由本代已经达到确认点的数据更新。
    pub confirmed_bytes: u64,
    /// 本轮的自动重试消耗；普通暂停不补充，只有明确确认网络耗尽才重开。
    pub retries_used: u8,
    /// 包含探测和重传的实际正文量，切换镜像也不清零。
    pub received_bytes: u64,
    /// 尚在网络工人私有缓冲中的实体字节，丢弃和交付都会扣回。
    pub in_flight_bytes: u64,
    /// 当前顺序响应写入的前缀，未完成的流不能将它用作断点。
    pub staged_bytes: u64,
    pub bytes_per_second: u64,
    // 本进程写入该任务正文的累计字节，重传也消耗写盘带宽。
    pub written_bytes: u64,
    pub disk_write_bytes_per_second: u64,
    /// 总长或有效速率未知、暂停及终态不返回时间估计。
    pub eta: Option<Duration>,
    pub integrity: Option<Integrity>,
    /// 保留底层失败类别，方便宿主区分网络异常与目标冲突。
    pub error: Option<Arc<DownloadError>>,
}

impl TaskSnapshot {
    // 稳定阶段依赖日志提交，失败时留下冲突证据供重新对账。
    pub(super) fn settle_journal(&mut self, phase: Phase, result: std::io::Result<()>) {
        self.phase = match result {
            Ok(()) => phase,
            Err(error) => {
                self.error = Some(Arc::new(DownloadError::Io(error)));
                Phase::RecoveryConflict
            }
        };
    }

    pub(super) fn publication_failed(&self) -> bool {
        self.phase == Phase::Publishing && self.error.is_some()
    }

    /// 本进程不会再次调度发布失败。等待者收到错误，重启仍可继续对账。
    pub(super) fn stable(&self) -> bool {
        self.phase.is_settled() || self.publication_failed()
    }

    // 顺序 EOF 只证明已写前缀，范围日志则提供本代经过确认的区间。
    pub(super) fn restore_coverage(&mut self, eof: Option<u64>, ranges: Option<&super::recovery::RangeResume>) {
        if let Some(length) = eof {
            self.total = Some(length);
            self.staged_bytes = length;
        }
        if let Some(ranges) = ranges {
            self.total = Some(ranges.layout.length);
            self.confirmed_bytes = ranges.confirmed.iter().map(|span| span.end - span.start).sum();
        }
    }

    // 归档快照只从成功发布的凭据取长度与完整性。旧任务保留实际终态和错误。
    pub(super) fn archived(item: super::recovery::Recovered) -> Self {
        let proof = item.publication.filter(|_| item.phase == Phase::Completed);
        let error = item.error.map(|cause| Arc::new(DownloadError::Io(std::io::Error::other(cause))));
        TaskSnapshot {
            phase: item.phase,
            total: proof.map(|p| p.length),
            confirmed_bytes: proof.map_or(0, |p| p.length),
            retries_used: item.retries.used,
            integrity: proof.map(|p| p.integrity),
            error,
            ..TaskSnapshot::queued(item.key.task, None)
        }
    }

    pub(super) fn apply_rates(&mut self, (wire, useful): (u64, u64), writes: u64) {
        self.bytes_per_second = wire;
        self.disk_write_bytes_per_second = writes;
        self.eta = eta(self.total, self.confirmed_bytes.max(self.staged_bytes), useful);
    }

    // 刚入队时只有规格声明的总长，尚无网络、暂存或发布证据。
    pub(super) fn queued(id: TaskId, total: Option<u64>) -> Self {
        Self {
            id,
            phase: Phase::Queued,
            total,
            confirmed_bytes: 0,
            retries_used: 0,
            received_bytes: 0,
            in_flight_bytes: 0,
            staged_bytes: 0,
            bytes_per_second: 0,
            written_bytes: 0,
            disk_write_bytes_per_second: 0,
            eta: None,
            integrity: None,
            error: None,
        }
    }
}

/// 五秒内的速率平滑短时突发；采样点间隔限定内存占用。
const WINDOW: Duration = Duration::from_secs(5);
const SAMPLE: Duration = Duration::from_millis(200);

#[derive(Clone, Copy)]
struct Sample {
    at: Instant,
    received: u64,
    useful: u64,
}

pub(crate) struct Meter {
    samples: VecDeque<Sample>,
    received: u64,
    useful: u64,
    // 上一次实际接收时间用于判定连接现在是否空闲。
    changed: Instant,
}

impl Meter {
    pub(crate) fn new(now: Instant) -> Self {
        // 首个字节相对于任务建立时刻计时。
        let origin = Sample { at: now, received: 0, useful: 0 };
        Self { samples: VecDeque::from([origin]), received: 0, useful: 0, changed: now }
    }

    /// 按时间合并，而非每个 socket read 追加一行，极高吞吐时也保持有界。
    fn sample(&mut self, now: Instant) {
        if self.samples.back().is_none_or(|last| now.duration_since(last.at) >= SAMPLE) {
            self.samples.push_back(Sample { at: now, received: self.received, useful: self.useful });
        }
        // 保留窗口左边的一个基准点，计算查询时刻与基准的差量。
        while let Some(next) = self.samples.get(1) {
            if now.duration_since(next.at) < WINDOW {
                break;
            }
            self.samples.pop_front();
        }
    }

    pub(super) fn received(&mut self, now: Instant, bytes: u64) {
        if now.duration_since(self.changed) >= WINDOW {
            // 长时间没有读取时，旧数据已经离开窗口，不应进入新一轮速率。
            self.samples.clear();
            self.samples.push_back(Sample { at: now - WINDOW, received: self.received, useful: self.useful });
        }
        self.sample(now);
        self.received = self.received.saturating_add(bytes);
        self.changed = now;
    }

    pub(super) fn advance(&mut self, now: Instant, useful: u64) {
        // 切换新代时旧逻辑速度不再适用，实际接收的累计值仍应向用户报告。
        if useful < self.useful {
            for point in &mut self.samples {
                point.useful = useful;
            }
            self.useful = useful;
        }
        self.sample(now);
        self.useful = useful;
    }

    /// 此计数贯穿镜像切换和重新探测的全部请求。
    pub(super) fn total_received(&self) -> u64 {
        self.received
    }

    /// 父任务按轮询间隔提交新增正文；空轮询只查询速率，不能刷新上次收包时间。
    pub(crate) fn network_rate(&mut self, now: Instant, bytes: u64) -> u64 {
        if bytes > 0 {
            self.received(now, bytes);
        }
        self.rates(now).0
    }

    /// 分别输出实际接收和文件有效进展，重传只影响前者。
    pub(super) fn rates(&mut self, now: Instant) -> (u64, u64) {
        self.sample(now);
        let Some(base) = self.samples.front() else {
            return (0, 0);
        };
        if now.duration_since(self.changed) >= WINDOW {
            return (0, 0);
        }
        let time = now.duration_since(base.at).min(WINDOW);
        (per_second(self.received - base.received, time), per_second(self.useful.saturating_sub(base.useful), time))
    }
}

/// 乘以十亿使用宽整数。精确到秒的 ETA 向上取整，避免剩余若干字节被显示为零秒。
fn per_second(bytes: u64, elapsed: Duration) -> u64 {
    let nanos = elapsed.as_nanos();
    let value = (u128::from(bytes) * 1_000_000_000).checked_div(nanos).unwrap_or(0);
    u64::try_from(value).unwrap_or(u64::MAX)
}

pub(super) fn eta(total: Option<u64>, logical: u64, speed: u64) -> Option<Duration> {
    // 无法证明剩余量时保持未知，避免把缺失长度当成空文件。
    let left = total?.checked_sub(logical)?;
    (speed > 0).then(|| Duration::from_secs(left.div_ceil(speed)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_keeps_received_bytes_but_never_doubles_logical_progress() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        let next = start + Duration::from_secs(1);
        // 40 个字节来自重传，只有 80 个字节可用于剩余时间估计。
        meter.received(next, 120);
        meter.advance(next, 80);
        assert_eq!(meter.rates(next), (120, 80));
        assert_eq!(eta(Some(81), 80, 80), Some(Duration::from_secs(1)));
        assert_eq!(eta(None, 80, 80), None);
        // 父任务仍会定期轮询，零增量不能推迟真实停传的归零时间。
        assert!(meter.network_rate(next + SAMPLE, 0) > 0);
        assert_eq!(meter.network_rate(next + WINDOW, 0), 0);
        assert_eq!(meter.rates(next + WINDOW), (0, 0));
        meter.advance(next + WINDOW, 0);
        assert_eq!(meter.total_received(), 120);
        assert_eq!(eta(Some(20), 0, 0), None);
    }
    #[test]
    fn release_from_idle_does_not_count_the_previous_burst() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        meter.received(start + SAMPLE, 10000);
        let resumed = start + WINDOW + WINDOW;
        meter.received(resumed, 50);
        // 前一批字节已在五秒窗外，仅新收到的五十字节参与速率。
        assert_eq!(meter.rates(resumed).0, 10);
        assert_eq!(meter.total_received(), 10050);
    }
}
