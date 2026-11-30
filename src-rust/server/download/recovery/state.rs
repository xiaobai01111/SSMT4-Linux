//! 持久意图和对外阶段相互独立。恢复工作读取意图后才决定是否分派网络。

use super::{Generation, Phase, TransferJournal, invalid};
use std::io;

/// Core 正常停止保留 Run；Pause 和 Cancel 由用户请求明确提交。
#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum Intent {
    Run,
    Pause,
    // 与普通暂停分开：只有确认这类暂停的显式操作才允许开启新一轮网络预算。
    NetworkPause,
    Cancel,
}

/// 错误字符串仅来自不带源 URL 和凭据的状态诊断。
pub(in super::super) struct Change<'a> {
    pub(in super::super) phase: Phase,
    // 未指定意图的阶段变化保留上一次持久控制请求。
    pub(in super::super) intent: Option<Intent>,
    pub(in super::super) error: Option<&'a str>,
}

impl TransferJournal {
    /// Publishing 的推进只能走专用发布方法，避免用控制回执覆盖发布证据。
    pub(in super::super) fn set_phase(&self, key: Generation, change: Change<'_>) -> io::Result<()> {
        if matches!(change.phase, Phase::Publishing | Phase::Completed | Phase::RecoveryConflict) {
            return Err(invalid("此下载阶段须由专用操作提交"));
        }
        // 代号比较保护新代状态，不接收仍持有旧句柄的控制回执。
        self.update(key, |record| {
            record.writable()?;
            record.phase = change.phase;
            if let Some(intent) = change.intent {
                record.intent = intent;
            }
            record.error = change.error.map(str::to_owned);
            Ok(())
        })
    }

    pub(super) fn flag_conflict(&self, key: Generation, reason: &str) -> io::Result<()> {
        self.update(key, |record| {
            record.phase = Phase::RecoveryConflict;
            record.error = Some(reason.to_owned());
            Ok(())
        })
    }
}
