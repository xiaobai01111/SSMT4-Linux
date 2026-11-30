//! 先观察整个窗口，再裁决是否唤醒普通暂停。
//! 网络暂停只能由收到显式继续的父任务确认。

use super::{DownloadError, DownloadManager, Frozen, Outcome, TaskSnapshot, Window, at, failure, invalid};
use crate::server::download::Phase;
use std::{io, path::Path};

fn network_reason(snap: &TaskSnapshot) -> Option<&str> {
    match (snap.phase, snap.error.as_deref()) {
        (Phase::Paused, Some(DownloadError::NetworkPaused(reason))) => Some(reason),
        _ => None,
    }
}

// 只确认真实注册的私有传输，不使用预留但从未派发的编号。即使最后一项确认失败，
// 已确认的兄弟也仍是普通暂停；
// 父日志还未入队，重启不会派发任何一项。
pub(crate) fn ack_network_pauses(manager: &DownloadManager, task: (&Path, i64)) -> io::Result<()> {
    let frozen = Frozen::load(task.0, task.1)?;
    for index in manager.game_members(&frozen)? {
        let id = frozen.id_at(index)?;
        if network_reason(&manager.snapshot(id).map_err(failure)?).is_some() {
            manager.ack_network_pause(id).map_err(failure)?;
        }
    }
    Ok(())
}

#[derive(Default)]
pub(super) struct Observation {
    pub network: bool,
    pub bytes: u64,
    pub confirmed: u64,
    pub received: u64,
    pub written: u64,
}

// 已发布的 transfer 只证明下载量；
// 游戏安装开始之前仍须通过整份树的文件身份校验。
impl Window<'_> {
    pub(super) fn observe_active(&mut self) -> io::Result<Observation> {
        let mut poll = Observation { received: self.completed_received, written: self.completed_written, ..Observation::default() };
        self.resumes.clear();
        let mut cursor = 0;
        while cursor < self.active.len() {
            let index = self.active[cursor];
            let size = self.frozen.plan.assets[index].size;
            let snap = self.snapshot(index)?;
            poll.written += snap.written_bytes;
            poll.received = poll.received.saturating_add(snap.received_bytes);
            if snap.phase == Phase::Completed {
                self.published += size;
                self.completed_written += snap.written_bytes;
                self.completed_received = self.completed_received.saturating_add(snap.received_bytes);
                self.completed.push_back(self.active.swap_remove(cursor));
                continue;
            }
            self.check_member(index, &snap)?;
            // 把唤醒延后到全组扫描完；列表靠前的普通暂停不能越过靠后的网络标记。
            if network_reason(&snap).is_some() {
                poll.network = true;
            } else if snap.phase == Phase::Paused {
                self.resumes.push(snap.id);
            }
            poll.confirmed += snap.confirmed_bytes.min(size);
            poll.bytes += snap.confirmed_bytes.max(snap.staged_bytes).saturating_add(snap.in_flight_bytes).min(size);
            cursor += 1;
        }
        // 已完成队列可能有数万小文件，只累加新增发布量，不在每一轮遍历整份历史。
        poll.bytes += self.published;
        Ok(poll)
    }

    // 不能让一个网络暂停吞掉另一成员的磁盘、完整性或不确定发布错误。
    fn check_member(&self, index: usize, snap: &TaskSnapshot) -> io::Result<()> {
        let path = &self.frozen.plan.assets[index].path;
        match (snap.phase, &snap.error) {
            (Phase::Failed | Phase::RecoveryConflict | Phase::Publishing, Some(error)) => Err(at(path, io::Error::other(error.clone()))),
            (Phase::Failed | Phase::RecoveryConflict | Phase::Cancelled, _) => Err(at(path, invalid("成员未成功发布"))),
            _ => Ok(()),
        }
    }

    fn request_stops(&self, cancel: bool) -> io::Result<()> {
        let mut problem = None;
        // 先通知所有写者。写停机意图失败时不等待仍未收到停机的写者，也不伪造排空回执。
        for &index in &self.active {
            if let Err(error) = self.stop_one(index, cancel) {
                problem.get_or_insert(error);
            }
        }
        problem.map_or(Ok(()), |error| Err(io::Error::new(io::ErrorKind::WouldBlock, error)))
    }

    // 排空分为通知、等待两步，不能在首个慢写者上阻塞后才给其余写者发停止信号。
    pub(super) fn drain(&self, cancel: bool) -> io::Result<Outcome> {
        self.request_stops(cancel)?;
        let mut problem = None;
        let mut reason = None;
        let mut received = self.published;
        for &index in &self.active {
            // Publishing 可能晚于控制请求完成；
            // 待全部稳定再报告进度或成员错误。
            match self.settled(index, cancel, &mut reason) {
                Ok(confirmed) => {
                    received += confirmed;
                }
                Err(error) => {
                    problem.get_or_insert(error);
                }
            }
        }
        if let Some(error) = problem {
            return Err(error);
        }
        Ok(if cancel { Outcome::Cancelled } else { Outcome::Paused { reason, received } })
    }

    fn settled(&self, index: usize, cancel: bool, reason: &mut Option<String>) -> io::Result<u64> {
        let snap = self.manager.wait(self.frozen.id_at(index)?).map_err(failure)?;
        if cancel {
            return Ok(0);
        }
        self.check_member(index, &snap)?;
        if reason.is_none() {
            *reason = network_reason(&snap).map(str::to_owned);
        }
        // 进度只保留排空后的确认点，不能把丢弃的网络缓冲或顺序流前缀当成断点。
        Ok(snap.confirmed_bytes.min(self.frozen.plan.assets[index].size))
    }

    fn stop_one(&self, index: usize, cancel: bool) -> io::Result<()> {
        let snap = self.snapshot(index)?;
        if snap.phase.is_settled() && !(cancel && snap.phase == Phase::Paused) {
            return Ok(());
        }
        let stop = if cancel { self.manager.cancel(snap.id) } else { self.manager.pause(snap.id) };
        match stop {
            Ok(_) => Ok(()),
            Err(DownloadError::State(phase)) if phase.is_settled() => Ok(()),
            Err(e) => Err(failure(e)),
        }
    }
}
