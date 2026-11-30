//! 安装计量只属于当前执行轮次，重放从实际起点重新报告，不更改持久任务状态。
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct InstallProgress {
    pub(crate) stage: Stage,
    #[serde(skip)]
    pub(crate) boundary: bool,
    pub(super) entries: u64,
    // 归档总条数可能未知；字节总量取自安装计划。
    total_entries: Option<usize>,
    bytes: u64,
    total_bytes: Option<u64>,
    // 历史计数可恢复，旧速率不能在重启后显示为正在写盘。
    #[serde(default, skip_deserializing)]
    pub(crate) disk_write_bytes_per_second: Option<u64>,
    elapsed_ms: u64,
}

// 阶段名同时用于 IPC 和数据库，
// serde 保证重启读取和运行时发出的拼写一致。
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Stage {
    Assembling,
    Extracting,
    Syncing,
    CheckingMedia,
    VerifyingMedia,
    Indexing,
    Hashing,
}

pub(crate) type Report<'a> = &'a dyn Fn(InstallProgress);
pub(crate) struct Meter<'a> {
    report: Report<'a>,
    value: InstallProgress,
    start: Instant,
    last: Instant,
    disk: crate::server::download::Meter,
    pending_writes: u64,
}

impl<'a> Meter<'a> {
    pub fn start(report: Report<'a>, stage: Stage, totals: (Option<usize>, Option<u64>)) -> Self {
        let now = Instant::now();
        let value = InstallProgress {
            stage,
            boundary: true,
            entries: 0,
            total_entries: totals.0,
            bytes: 0,
            total_bytes: totals.1,
            disk_write_bytes_per_second: Some(0),
            elapsed_ms: 0,
        };
        report(value);
        Self { report, value, start: now, last: now, disk: crate::server::download::Meter::new(now), pending_writes: 0 }
    }

    // 内部按成功写入的块和验收的条目计数；
    // 只有采样和阶段边界需要取得任务锁。
    pub fn add(&mut self, entries: u64, bytes: u64) {
        self.value.entries += entries;
        self.value.bytes += bytes;
        if self.last.elapsed() >= Duration::from_millis(125) {
            self.emit(false);
        }
    }

    // 稀疏空洞、恢复的检查点以及校验读取不能计为本轮写入。
    pub fn wrote(&mut self, bytes: u64) {
        self.pending_writes += bytes;
    }

    // 完成计量后立即发出末帧，包括不足一个采样周期的小包。
    pub fn flush(&mut self) {
        self.emit(true);
    }

    fn emit(&mut self, boundary: bool) {
        self.value.boundary = boundary;
        self.last = Instant::now();
        self.value.disk_write_bytes_per_second = Some(self.disk.network_rate(self.last, std::mem::take(&mut self.pending_writes)));
        self.value.elapsed_ms = self.start.elapsed().as_millis() as u64;
        (self.report)(self.value);
    }
}
