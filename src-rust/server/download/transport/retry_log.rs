//! 失败尝试沿用父任务号；
//! 来源只保存冻结清单中的序号，避免输出下载地址。
use super::{
    TransferError,
    retry::{RetryKey, Unit},
};
use crate::logging::{Event, Level};
use std::time::Instant;

#[derive(Clone, Copy)]
pub(super) struct Attempt {
    pub parent: i64,
    pub transfer: i64,
}

impl Attempt {
    pub(super) fn report(self, key: RetryKey, (error, started): (&TransferError, Instant), retry: (u8, Option<Instant>)) {
        let (count, until) = retry;
        let name = if until.is_some() { "retry_scheduled" } else { "attempt_failed" };
        // 单元类别能区分探测、整流和分段故障。
        let stage = match key.unit {
            Unit::Probe => "probe",
            Unit::Stream => "stream",
            Unit::Block(_) => "range",
        };
        let mut event = Event::new(Level::Warning, ("download", name), "下载来源请求失败")
            .with_task(self.parent)
            .with_error("DOWNLOAD_ATTEMPT", error)
            .elapsed_since(started);
        // 重试计数取自同一次预算事务；
        // 等待时长与实际网络耗时分别记录。
        event.phase = Some(stage.into());
        event.source_index = Some(key.source);
        event.retry_count = Some(count);
        event.transfer_id = Some(self.transfer.to_string());
        event.wait_ms = until.map(|time| time.saturating_duration_since(Instant::now()).as_millis() as u64);
        event.record();
    }
}
