//! 回执只含固定原因和可核实的计数，不传递原始错误文本。

use serde::Serialize;
use std::{cell::Cell, fmt, io};

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Kind {
    CollectorDropped,
    CollectorIncomplete,
    RelayDropped,
    RelayRejected,
    RelayUnavailable,
    RelayTimeout,
    WriterDropped,
    WriterRejected,
    WriterUnavailable,
    OutputIncomplete,
    RawOutputTruncated,
    RawOutputIncomplete,
}

#[derive(Serialize)]
pub(in crate::server::game_launch) struct Warning {
    kind: Kind,
    // 断管或超时不能推断有多少内容尚未到达，不用零伪装成已知数量。
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
}

impl Warning {
    pub(super) fn flag(kind: Kind) -> Self {
        Self { kind, count: None }
    }

    fn counted(kind: Kind, count: u64) -> Option<Self> {
        // 已知为零表示没有损失，与数量未知但仍需上报的故障分开。
        (count != 0).then_some(Self { kind, count: Some(count) })
    }
}

impl fmt::Display for Warning {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 日志记录固定原因代号，便于检索；前端按回执字段翻译，不解析正文。
        match self.count {
            Some(count) => write!(f, "{:?}（{count} 条）", self.kind),
            None => write!(f, "{:?}", self.kind),
        }
    }
}

// 只有失败才构造回执条目；每种来源的计数独立，不把同一条记录重复相加。
#[derive(Default)]
pub(super) struct Loss {
    pub collector_incomplete: bool,
    pub collector_dropped: u64,
    pub raw_output_truncated: bool,
    pub raw_output_incomplete: bool,
    // 会话元数据可只读借用：提交日志时只更新各自的失败计数。
    relay_dropped: Cell<u64>,
    relay_rejected: Cell<u64>,
    relay_unavailable: Cell<bool>,
}

impl Loss {
    pub fn submit_failed(&self, error: io::ErrorKind) {
        let counter = match error {
            io::ErrorKind::WouldBlock => &self.relay_dropped,
            io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput => &self.relay_rejected,
            _ => {
                self.relay_unavailable.set(true);
                return;
            }
        };
        // 计数只是拒收的记录；传输中断未确认的数量只能继续标为未知。
        let previous = counter.get();
        counter.set(previous.saturating_add(1));
    }

    pub fn warnings(&self, standalone: bool) -> Vec<Warning> {
        let (dropped, rejected, unavailable) = if standalone {
            (Kind::WriterDropped, Kind::WriterRejected, Kind::WriterUnavailable)
        } else {
            (Kind::RelayDropped, Kind::RelayRejected, Kind::RelayUnavailable)
        };
        // 快照中的统计分别属于采集器与本进程，不能拿任一方的数覆盖另一方。
        let relay_dropped = self.relay_dropped.get();
        let relay_rejected = self.relay_rejected.get();
        let mut warnings = Vec::new();
        warnings.extend(Warning::counted(Kind::CollectorDropped, self.collector_dropped));
        warnings.extend(Warning::counted(dropped, relay_dropped));
        warnings.extend(Warning::counted(rejected, relay_rejected));
        warnings.extend(self.collector_incomplete.then(|| Warning::flag(Kind::CollectorIncomplete)));
        warnings.extend(self.relay_unavailable.get().then(|| Warning::flag(unavailable)));
        warnings.extend(self.raw_output_truncated.then(|| Warning::flag(Kind::RawOutputTruncated)));
        warnings.extend(self.raw_output_incomplete.then(|| Warning::flag(Kind::RawOutputIncomplete)));
        warnings
    }

    // 开通转发失败和收尾发现断管可能是同一故障，不重复展示。
    pub fn duplicate_shutdown_reason(&self, reason: Kind) -> bool {
        if matches!(reason, Kind::RelayUnavailable) {
            return self.relay_unavailable.get();
        }
        false
    }
}
