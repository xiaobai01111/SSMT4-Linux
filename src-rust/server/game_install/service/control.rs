//! 控制与下载交接共享父任务锁。可暂停阶段先停派工；
//! 完成的卷不能代表整个任务可开始安装。

use super::{Record, Service, State, transfer};
use crate::server::{download::DownloadManager, proton::DownloadJob};
use std::io;

#[derive(Clone, Copy)]
pub(crate) enum Control {
    Pause,
    Resume,
    Cancel,
}

impl Control {
    // 同一意图是幂等操作，不改编号、队列位置或上一条排空请求。
    pub(crate) fn accepted(self, phase: &str) -> bool {
        match self {
            Self::Pause => matches!(phase, "pausing" | "paused"),
            Self::Resume => matches!(phase, "queued" | "downloading"),
            Self::Cancel => matches!(phase, "cancelling" | "cancelled"),
        }
    }
    fn game_phase(self, r: &Record) -> io::Result<Option<&'static str>> {
        let phase = r.phase.as_str();
        if self.accepted(phase) || matches!((self, phase), (Self::Resume, "resolving")) {
            return Ok(None);
        }
        self.game_transition(phase, r.first_transfer.is_some()).map(Some).ok_or_else(|| io::Error::other("当前游戏安装阶段不接受此操作"))
    }

    // 快照和实际控制共用同一组可变更阶段。幂等应答不代表可再次执行。
    pub(crate) fn game_transition(self, phase: &str, bound: bool) -> Option<&'static str> {
        match (self, phase) {
            // 解析清单时尚可停止，排空暂停写者时也可改为取消。
            (Self::Pause | Self::Cancel, "resolving") | (Self::Cancel, "pausing") => self.transfer_transition("queued", bound),
            // 等待确认已没有在途写者，可直接固化终态。
            (Self::Cancel, Self::AWAITING_INSTALLER) => Some("cancelled"),
            _ => self.transfer_transition(phase, bound),
        }
    }

    // 游戏成员与普通下载共用阶段语义，各自判断当前是否持有写者。
    pub(crate) fn transfer_transition(self, phase: &str, bound: bool) -> Option<&'static str> {
        match (self, phase) {
            (Self::Resume, "paused") => Some("queued"),
            (Self::Pause, "queued" | "downloading") => Some(stopped(bound, ("pausing", "paused"))),
            (Self::Cancel, "queued" | "paused" | "downloading") => Some(stopped(bound, ("cancelling", "cancelled"))),
            _ => None,
        }
    }

    pub(crate) const AWAITING_INSTALLER: &'static str = "awaiting_installer";
}

// 父日志尚无成员号时不可能有写者；已经授权的编号段则必须逐一核对停止。
fn stopped(bound: bool, phases: (&'static str, &'static str)) -> &'static str {
    if bound { phases.0 } else { phases.1 }
}

impl Service {
    pub(crate) fn control(&self, manager: &DownloadManager, id: i64, command: Control) -> io::Result<Option<DownloadJob>> {
        // 由 apply_control 持父任务锁确认可继续，再清除冻结成员的网络暂停。
        self.apply_control(id, command, || transfer::ack_network_pauses(manager, (&self.root, id)))
    }

    pub(super) fn apply_control(&self, id: i64, command: Control, ack: impl FnOnce() -> io::Result<()>) -> io::Result<Option<DownloadJob>> {
        let mut state = self.lock()?;
        state.require_open()?;
        // 没有活动游戏记录时交回组件或历史分派，不凭数字猜测私有成员。
        let State { active, receipts, .. } = &mut *state;
        let Some(slot) = active.get_mut(&id) else {
            return Ok(None);
        };
        let Some(next) = command.game_phase(&slot.record)? else {
            return slot.snapshot(receipts).map(Some);
        };
        if next == "cancelled" {
            return self.end(&mut state, id, ("cancelled", None)).map(Some);
        }
        // 即使用户暂停抢先落盘，子任务也可能同时耗尽重试。显式继续始终核对冻结成员。
        if next == "queued" && slot.record.first_transfer.is_some() {
            slot.attached(&self.root)?;
            ack()?;
        }
        // 确认没有派发副作用；只有本次父日志同时提交新意图并清除旧原因后才能联网。
        slot.persist((&self.root, receipts), |r| {
            r.phase = next.into();
            r.error = None;
        })?;
        self.wake.notify_all();
        Ok(Some(slot.public()))
    }

    // 持锁至数据库事务结束；查询者不应先看到失败而后找不到已提交的历史行。
    pub(super) fn end(&self, state: &mut State, id: i64, reason: (&str, Option<String>)) -> io::Result<DownloadJob> {
        let (slot, receipts) = state.editing(id)?;
        slot.persist((&self.root, receipts), |r| {
            r.phase = reason.0.into();
            r.error = reason.1;
        })?;
        self.finish_stop(state, id)
    }

    pub(super) fn finish_stop(&self, state: &mut State, id: i64) -> io::Result<DownloadJob> {
        let (slot, receipts) = state.editing(id)?;
        slot.record.record_stop(&slot.stages)?;
        slot.persist((&self.root, receipts), |r| r.settled = true)?;
        let row = slot.snapshot(receipts)?;
        state.retire(id)?;
        self.wake.notify_all();
        Ok(row)
    }

    pub(super) fn complete(&self, id: i64) -> io::Result<()> {
        let mut state = self.lock()?;
        let (slot, receipts) = state.editing(id)?;
        // publish/finish_installer 先提交 SQLite；
        // 这里的任何错误只重放结算，不反记失败。
        slot.persist((&self.root, receipts), |r| {
            r.phase = "complete".into();
            r.settled = true;
        })?;
        state.retire(id)?;
        self.wake.notify_all();
        drop(state);
        // 大量文件回收不持任务锁；失败保留持久清单供重启续做，不把成功安装反记失败。
        if let Err(error) = crate::server::game_install::retire::finish(&self.root, id) {
            crate::logging::business::recovery("game_install", Some(id), &error.to_string());
        }
        crate::server::cache_management::settled(crate::server::cache_management::Source::GameInstall);
        Ok(())
    }
}
