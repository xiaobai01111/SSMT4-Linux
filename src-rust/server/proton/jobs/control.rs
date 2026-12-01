//! 控制先保存版本意图，再请求归档写入者排空；安装交接使用同一个账本锁。

use super::{Center, DownloadJob, Store, TaskId};
use crate::UiIssue;
use std::io;

pub(in super::super) use crate::server::game_install::service::Control;

// transition 只裁决业务阶段；它本身不派工，也不对底层传输发出请求。
impl Control {
    pub(super) fn transition(self, phase: &str, bound: bool) -> io::Result<Option<&'static str>> {
        use Control::*;
        // 相同意图重复提交不会移动队列位置，也不向写入者重复发送控制。
        if self.accepted(phase) {
            return Ok(None);
        }
        match (self, phase) {
            // 即使归档任务已经完成，安装边界之后也不接受迟到的命令。
            (_, "verifying" | "extracting" | "publishing") => {
                Err(io::Error::other(UiIssue::new("DOWNLOAD_INSTALL_STARTED", "安装已开始，不能更改此任务。")))
            }
            (Resume, "paused") => Ok(Some("queued")),
            (Pause, "queued" | "downloading") => Ok(Some(stop_phase(("paused", "pausing"), phase, bound))),
            (Cancel, "queued" | "paused" | "downloading") => Ok(Some(stop_phase(("cancelled", "cancelling"), phase, bound))),
            _ => Err(io::Error::other(UiIssue::new("DOWNLOAD_INVALID_PHASE", "当前阶段不接受此操作。"))),
        }
    }

    fn accepted(self, phase: &str) -> bool {
        match self {
            Self::Resume => matches!(phase, "queued" | "downloading"),
            Self::Pause => matches!(phase, "paused" | "pausing"),
            Self::Cancel => matches!(phase, "cancelled" | "cancelling"),
        }
    }
}

// 已占槽的解析、缓存检查和归档传输均须交回执行权，不能立刻宣告停止。
fn stop_phase(states: (&'static str, &'static str), phase: &str, bound: bool) -> &'static str {
    if bound || phase == "downloading" { states.1 } else { states.0 }
}

impl Center<'_> {
    pub(in super::super) fn control(&self, id: i64, command: Control) -> io::Result<DownloadJob> {
        self.accepting()?;
        if let Some(row) = self.games.control(self.manager, id, command)? {
            return Ok(row);
        }
        let mut store = self.ledger()?;
        self.accepting()?;
        if let Some(row) = store.control_launcher(self.manager, id, command)? {
            return Ok(row);
        }
        if let Some(row) = store.control_remote(id, command)? {
            return Ok(row);
        }
        if let Some(row) = self.control_migoto(&mut store, id, command)? {
            return Ok(row);
        }
        self.control_component(&mut store, id, command)
    }

    // 兼容层可能关联底层传输；其他任务不应进入这一步。
    fn control_component(&self, store: &mut Store, id: i64, command: Control) -> io::Result<DownloadJob> {
        let (phase, task) = store.state(id)?;
        let Some(next) = command.transition(&phase, task.is_some())? else {
            return self.snapshot(store.public(id)?);
        };
        // 清预算不启动归档；若下一步父日志写失败，重启后仍是暂停，可幂等重试。
        if let Some(task) = task.filter(|_| next == "queued") {
            self.manager.ack_network_pause(task).map_err(io::Error::other)?;
        }
        // 暂停和取消先持久化业务意图，再让原生写入者排空。
        store.phase(id, next)?;
        self.wake.notify_all();
        if let Some(task) = task.filter(|_| matches!(next, "pausing" | "cancelling")) {
            self.interrupt(store, (id, task), (&phase, next))?;
        }
        self.snapshot(store.public(id)?)
    }

    // queued 或 paused 仍可能持有底层目标；此时取消不能只改界面账本。
    fn interrupt(&self, store: &mut Store, (id, task): (i64, TaskId), (previous, intent): (&str, &str)) -> io::Result<()> {
        // 底层控制返回不是排空证明；文件已经发布时也不能反向进入安装。
        let drained = match self.stop_transfer(task, intent == "cancelling") {
            Ok(drained) => drained,
            // 写意图后的临时 I/O 错误不是排空证明。工人按已登记的意图继续核对。
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(error),
            Err(error) => return store.fail(id, &error.to_string()),
        };
        // 仅未占槽的任务可以在这里直接确认。活动执行者在归还库锁前亲自确认。
        if drained && matches!(previous, "queued" | "paused") {
            let settled = if intent == "pausing" { "paused" } else { "cancelled" };
            self.settle_transfer(store, (id, Some(task)), (intent, settled))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod download_center {
    use super::{Control, UiIssue};

    #[test]
    fn installation_rejects_every_control() {
        for phase in ["verifying", "extracting", "publishing"] {
            for command in [Control::Pause, Control::Resume, Control::Cancel] {
                // 缓存命中可能没有绑定传输，不能因此退回排队任务的控制分支。
                for bound in [false, true] {
                    let error = command.transition(phase, bound).unwrap_err();
                    assert_eq!(error.to_string(), "安装已开始，不能更改此任务。");
                    assert_eq!(UiIssue::from_io(&error).map(|issue| issue.code), Some("DOWNLOAD_INSTALL_STARTED"));
                }
            }
        }
    }
}
