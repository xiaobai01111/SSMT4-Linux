//! 归档的发布不可打断；版本任务的控制意图可以在此期间提交，并阻止后续安装。

use super::{Center, Store, acquisition::Source};
use crate::server::download::{DownloadError, Phase, TaskId, TaskSnapshot};
use std::{io, sync::MutexGuard, time::Duration};

// 跨宿主的下载没有本轮凭据，必须按冻结清单重新验证字节。
pub(super) struct Proof(pub(super) Option<TaskId>);

// 写回失败或服务正在关闭时，保留已公布的控制意图；不能据此清掉仍在写入的任务。
fn uncertain(error: DownloadError) -> io::Error {
    match error {
        DownloadError::Io(_) | DownloadError::Closed => io::Error::new(io::ErrorKind::WouldBlock, error),
        _ => io::Error::other(error),
    }
}

/// 一个已受理的意图只能在写入者的稳定阶段确认。另一种意图不是成功回执。
fn control_ack(phase: Phase, cancel: bool) -> Option<bool> {
    use Phase::*;
    match (phase, cancel) {
        (Completed, _) | (Paused, false) | (Cancelled, true) => Some(true),
        (Publishing | Cancelling, _) | (Pausing, false) => Some(false),
        _ => None,
    }
}

// 下载、暂停与取消都使用同一笔传输回执。排空时强制写入，不受一秒采样间隔限制。
fn sample_transfer((store, job): (&Store, i64), (phase, task): (&str, &TaskSnapshot), force: bool) -> io::Result<()> {
    let frame = crate::server::task_progress::Frame {
        phase,
        total: task.total,
        received: Some(task.confirmed_bytes.max(task.staged_bytes)),
        ..Default::default()
    };
    store.sample(job, frame, force)
}

impl Center<'_> {
    pub(super) fn await_archive(&self, job: i64, source: Source) -> io::Result<Option<Proof>> {
        let Source { id, submitted: mut fresh } = source;
        loop {
            let mut store = self.ledger()?;
            if !self.may_download(&mut store, job)? {
                return Ok(None);
            }
            let task = self.checked_transfer(id)?;
            sample_transfer((&store, job), ("downloading", &task), matches!(task.phase, Phase::Completed | Phase::Paused))?;
            // 控制和这次接手共用父账本锁；只有显式继续可以清除子任务的网络暂停。
            if let (Phase::Paused, Some(DownloadError::NetworkPaused(reason))) = (task.phase, task.error.as_deref()) {
                store.pause_network(job, reason.clone())?;
                return Ok(None);
            }
            if self.archive_ready(&task)? {
                return Ok(Some(Proof(fresh.then_some(id))));
            }
            // 启动时已完成的旧回执不能跳过哈希；本进程随后发布的才交给句柄凭据检查。
            fresh = true;
            self.wait_transfer(store)?;
        }
    }

    fn archive_ready(&self, task: &TaskSnapshot) -> io::Result<bool> {
        match task.phase {
            Phase::Completed => Ok(true),
            Phase::Cancelled | Phase::Cancelling => Err(io::Error::other("已绑定的传输遭到取消")),
            // 仅名额所有者可恢复网络请求；页面上的继续命令只让业务项重新排队。
            Phase::Paused => self.manager.resume(task.id).map(|_| false).map_err(io::Error::other),
            _ => Ok(false),
        }
    }

    fn checked_transfer(&self, id: TaskId) -> io::Result<TaskSnapshot> {
        // 退避可带本轮的网络错误；只有终态或无法推进的发布需要结束安装。
        let task = self.manager.snapshot(id).map_err(uncertain)?;
        match task.phase {
            Phase::RecoveryConflict | Phase::Failed => (),
            Phase::Publishing if task.error.is_some() => (),
            _ => return Ok(task),
        }
        // 直接保留原生错误类型；缺失原因的终态才根据阶段生成诊断。
        Err(match task.error {
            Some(error) => io::Error::other(error),
            None => io::Error::other(format!("下载已停止：{:?}", task.phase)),
        })
    }

    fn wait_transfer(&self, store: MutexGuard<'_, Store>) -> io::Result<()> {
        // 业务命令唤醒等待者，传输器自身的回执由有限期等待发现，不依赖界面轮询。
        drop(self.wake.wait_timeout(store, Duration::from_millis(120)).map_err(|_| io::Error::other("任务账本锁已失效"))?);
        Ok(())
    }

    // 结算时重新读取阶段，不用 worker 开始时的状态覆盖后来提交的暂停或取消。
    pub(super) fn finish_slot(&self, id: i64, result: io::Result<()>) -> io::Result<()> {
        let mut store = self.ledger()?;
        let (phase, task) = store.state(id)?;
        if matches!(phase.as_str(), "pausing" | "cancelling") {
            // 解析/缓存检查与控制竞争时舍弃过时结果，以用户已持久化的意图为准。
            drop(store);
            return self.drain_intent(id, task);
        }
        // 关闭打断的是宿主生命周期而不是用户操作；安装一旦开始则按真实结果结算。
        if phase == "downloading" && self.stopping() {
            return Ok(());
        }
        // registry::complete 已在发布事务中结清 job；此处绝不第二次写 complete。
        let executing = matches!(phase.as_str(), "downloading" | "verifying" | "extracting" | "publishing");
        if let Err(error) = result
            && executing
        {
            store.fail(id, &error.to_string())?;
        }
        Ok(())
    }

    fn pending_stop(phase: &str) -> Option<(&'static str, bool)> {
        match phase {
            "pausing" => Some(("paused", false)),
            "cancelling" => Some(("cancelled", true)),
            _ => None,
        }
    }

    fn drain_intent(&self, job: i64, task: Option<TaskId>) -> io::Result<()> {
        // 关闭不是取消；尚未结算的意图会在恢复网络工人之前重放。
        while !self.stopping() {
            let mut store = self.ledger()?;
            let phase = store.state(job)?.0;
            let Some((settled, cancel)) = Self::pending_stop(&phase) else {
                break;
            };
            // 稳定回执与稳定业务状态在这一把锁内衔接，不在中间接受继续命令。
            let drained = task.map_or(Ok(true), |id| self.stop_transfer(id, cancel));
            match drained {
                Ok(true) => {
                    return self.settle_transfer(&mut store, (job, task), (&phase, settled));
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Err(error),
                Err(error) => return store.fail(job, &error.to_string()),
                Ok(false) => self.wait_transfer(store)?,
            }
        }
        Ok(())
    }

    pub(super) fn settle_transfer(
        &self,
        store: &mut Store,
        (job, task): (i64, Option<TaskId>),
        (current, settled): (&str, &str),
    ) -> io::Result<()> {
        if let Some(id) = task {
            let snapshot = self.manager.snapshot(id).map_err(uncertain)?;
            sample_transfer((store, job), (current, &snapshot), true)?;
        }
        store.phase(job, settled)
    }

    /// 页面与恢复工人共用此判断，已接收控制不能伪装成写入者已停止。
    pub(super) fn stop_transfer(&self, id: TaskId, cancel: bool) -> io::Result<bool> {
        if let Some(ack) = control_ack(self.checked_transfer(id)?.phase, cancel) {
            return Ok(ack);
        }
        let reply = if cancel { self.manager.cancel(id) } else { self.manager.pause(id) };
        // 在读取快照与发命令之间，下载工人仍可能先行完成发布或进入失败终态。
        let phase = match reply {
            Ok(task) => task.phase,
            Err(DownloadError::State(_)) => self.checked_transfer(id)?.phase,
            Err(error) => return Err(uncertain(error)),
        };
        control_ack(phase, cancel).ok_or_else(|| io::Error::other(format!("无法更改传输状态：{phase:?}")))
    }
}
