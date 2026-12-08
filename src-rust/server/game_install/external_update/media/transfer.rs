//! 网络暂停只由显式重试确认；完整成员在下一次宿主启动时重读摘要。

use super::{Delta, Media, StagedMedia, at, invalid};
use crate::server::{
    download::{DownloadError, DownloadManager, MemberPlan, Phase, TaskId, TaskSnapshot},
    game_install::transfer::{Stamp, verify_checksum},
};
use std::{io, thread, time::Duration};

// 每个父任务只向原调度器提交小窗口，不创建自有连接或限速器。
const WINDOW: usize = 8;

pub(super) fn check_stop(stop: &dyn Fn() -> bool) -> io::Result<()> {
    if stop() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "外部更新已中断，可继续原计划"));
    }
    Ok(())
}

fn download_error(error: DownloadError) -> io::Error {
    match error {
        DownloadError::Io(error) => error,
        DownloadError::Closed | DownloadError::NetworkPaused(_) => io::Error::new(io::ErrorKind::Interrupted, error),
        other => io::Error::other(other),
    }
}

impl Media {
    // 通知使用冻结介质字节数，不代表外盘正文已重组或发布。
    pub(crate) fn stage<'a>(
        &'a self,
        (manager, stop): (&DownloadManager, &'a dyn Fn() -> bool),
        delta: &Delta,
        notify: &mut dyn FnMut(u64, u64),
    ) -> io::Result<StagedMedia<'a>> {
        self.check_selection((&delta.assets, delta.download_bytes))?;
        // 退役可能已移除介质目录；之后不能把空目录补回去继续派发。
        self.payload()?;
        let mut window = Window {
            media: self,
            manager,
            stop,
            live: Vec::new(),
            stamps: vec![None; self.record.assets.len()],
            next: 0,
            completed_bytes: 0,
        };
        if let Err(error) = window.run(delta.download_bytes, notify) {
            // 先排空兄弟写者再返回业务结果；失败不丢掉已确认的传输范围。
            window.pause().map_err(|pause| io::Error::new(pause.kind(), format!("{error}；暂停外部更新传输失败：{pause}")))?;
            return Err(error);
        }
        Ok(StagedMedia { media: self, stamps: window.stamps, stop })
    }
}

struct Window<'a> {
    media: &'a Media,
    manager: &'a DownloadManager,
    stop: &'a dyn Fn() -> bool,
    // live 只保留本轮仍需观察的序号；完成证明独立保留供后续逐文件构造。
    live: Vec<usize>,
    stamps: Vec<Option<Stamp>>,
    next: usize,
    completed_bytes: u64,
}

impl Window<'_> {
    // 同一工作线程发起控制与核对；没有脱离宿主生命周期的后台发布者。
    fn run(&mut self, total: u64, notify: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
        check_stop(self.stop)?;
        self.attach()?;
        let mut reported = None;
        loop {
            check_stop(self.stop)?;
            let available = self.observe()?;
            if reported != Some(available) {
                notify(available, total);
                reported = Some(available);
            }
            self.fill()?;
            // 只有填充结束仍无活跃成员时，才代表所有已选下标均完成。
            if self.live.is_empty() {
                return Ok(());
            }
            thread::sleep(Duration::from_millis(40));
        }
    }

    fn attach(&mut self) -> io::Result<()> {
        let mut resume = Vec::new();
        // 重启后先把已完成成员变为证明，而不是把所有历史成员装进活动窗口。
        let members = self.manager.game_members(self.media)?;
        for member in members {
            check_stop(self.stop)?;
            if let Some(id) = self.recover_member(member)? {
                resume.push(id);
            }
        }
        // 先确认已有网络暂停再统一唤醒；某项无法恢复时不启动新兄弟。
        for id in resume {
            check_stop(self.stop)?;
            self.manager.resume(id).map_err(download_error)?;
        }
        Ok(())
    }

    fn recover_member(&mut self, member: usize) -> io::Result<Option<TaskId>> {
        let snap = self.snapshot(member)?;
        snapshot_error(&snap).map_err(|error| self.at(member, error))?;
        if snap.phase == Phase::Completed {
            self.confirm(member).map_err(|error| self.at(member, error))?;
            return Ok(None);
        }
        self.live.push(member);
        self.ack_paused(&snap)
    }

    fn ack_paused(&self, snap: &TaskSnapshot) -> io::Result<Option<TaskId>> {
        if snap.phase != Phase::Paused {
            return Ok(None);
        }
        // 清除持久网络标记不会立即派工，后续仍须单独提交继续意图。
        if matches!(snap.error.as_deref(), Some(DownloadError::NetworkPaused(_))) {
            self.manager.ack_network_pause(snap.id).map_err(download_error)?;
        }
        Ok(Some(snap.id))
    }

    fn observe(&mut self) -> io::Result<u64> {
        let mut cursor = 0;
        let mut partial_bytes = 0;
        while cursor < self.live.len() {
            check_stop(self.stop)?;
            let member = self.live[cursor];
            if let Some(bytes) = self.observe_one(member)? {
                partial_bytes += bytes;
                cursor += 1;
            } else {
                self.live.swap_remove(cursor);
            }
        }
        // 活动样本每轮重算，已完成成员只在确认成功时计入一次。
        Ok(self.completed_bytes + partial_bytes)
    }

    fn observe_one(&mut self, member: usize) -> io::Result<Option<u64>> {
        let snap = self.snapshot(member)?;
        if snap.phase == Phase::Completed {
            self.confirm(member).map_err(|error| self.at(member, error))?;
            return Ok(None);
        }
        if snap.phase == Phase::Paused {
            return Err(self.at(member, paused(&snap)));
        }
        snapshot_error(&snap).map_err(|error| self.at(member, error))?;
        let (_, asset) = self.media.asset(member)?;
        // 在途区间先释放再确认；探测和重传的累计接收量不代表可用正文。
        Ok(Some(snap.confirmed_bytes.max(snap.staged_bytes).saturating_add(snap.in_flight_bytes).min(asset.size)))
    }

    fn fill(&mut self) -> io::Result<()> {
        while self.live.len() < WINDOW && self.next < self.stamps.len() {
            // 扫过的成员不再提交；恢复窗口里的子任务沿用既有日志。
            let member = self.next;
            self.next += 1;
            if self.stamps[member].is_some() || self.live.contains(&member) {
                continue;
            }
            self.submit(member)?;
        }
        Ok(())
    }

    fn submit(&mut self, member: usize) -> io::Result<()> {
        check_stop(self.stop)?;
        let parent = self.media.destination(member, false)?;
        self.manager.submit_game_member(self.media, member, &parent).map_err(|error| self.at(member, download_error(error)))?;
        // 仅成功提交的任务号可供控制，不能暂停尚未分配的相邻槽。
        self.live.push(member);
        Ok(())
    }

    fn snapshot(&self, member: usize) -> io::Result<TaskSnapshot> {
        // 控制与进度共用快照，正文仍须按发布证明单独确认。
        self.manager.snapshot(self.media.id_at(member)?).map_err(download_error)
    }

    fn at(&self, member: usize, error: io::Error) -> io::Error {
        // 报错仅展示签名资产名；镜像地址可能含签名参数。
        self.media.asset(member).map_or_else(std::convert::identity, |(_, asset)| at(asset.path, error))
    }

    fn confirm(&mut self, member: usize) -> io::Result<()> {
        let (index, asset) = self.media.asset(member)?;
        // 先固定独立文件句柄，再检查其身份与签名长度，避免路径替换绕过证明。
        let file = self.media.open_asset(index)?;
        let before = Stamp::capture(&file)?;
        if file.metadata()?.len() != asset.size {
            return Err(invalid("外部更新介质长度不符"));
        }
        // 下载器证明发布对象；恢复后的原 inode 还须按同一签名重新读取。
        if !self.manager.game_member_proof(self.media, member, &file)? {
            verify_checksum(&file, (asset.hash, asset.size), self.stop)?;
        }
        if Stamp::capture(&file)? != before {
            return Err(invalid("外部更新介质在校验期间被改写"));
        }
        self.stamps[member] = Some(before);
        self.completed_bytes += asset.size;
        Ok(())
    }

    fn pause(&self) -> io::Result<()> {
        // 先通知全部写者，再等待成功接收意图者；单项失败不能跳过排空兄弟。
        let requests: Vec<_> = self.live.iter().map(|&member| self.pause_one(member)).collect();
        let mut failure = None;
        for request in requests {
            if let Err(error) = request.and_then(|id| self.wait_paused(id)) {
                failure.get_or_insert(error);
            }
        }
        failure.map_or(Ok(()), Err)
    }

    fn wait_paused(&self, id: Option<TaskId>) -> io::Result<()> {
        id.map_or(Ok(()), |id| self.manager.wait(id).map(|_| ()).map_err(download_error))
    }

    fn pause_one(&self, member: usize) -> io::Result<Option<TaskId>> {
        let snap = self.snapshot(member)?;
        if snap.phase.is_settled() || snap.phase == Phase::Publishing && snap.error.is_some() {
            return Ok(None);
        }
        // 发布已有独立事务，控制不会撤销可能已生效的 rename。
        match self.manager.pause(snap.id) {
            Ok(_) => Ok(Some(snap.id)),
            Err(DownloadError::State(phase)) if phase.is_settled() => Ok(None),
            Err(error) => Err(download_error(error)),
        }
    }
}

fn snapshot_error(snap: &TaskSnapshot) -> io::Result<()> {
    // 不把校验、磁盘和发布错误混为网络暂停，后者才允许继续原传输。
    match (snap.phase, snap.error.as_deref()) {
        (Phase::Failed | Phase::Cancelled | Phase::RecoveryConflict | Phase::Publishing, Some(error)) => {
            Err(io::Error::other(error.to_string()))
        }
        (Phase::Failed | Phase::Cancelled | Phase::RecoveryConflict, None) => {
            Err(io::Error::other(format!("介质传输未完成：{:?}", snap.phase)))
        }
        _ => Ok(()),
    }
}

fn paused(snap: &TaskSnapshot) -> io::Error {
    // 网络详情由原下载器过滤，沿用其暂停原因及已消耗的重试次数。
    let reason = snap.error.as_ref().map_or_else(|| "外部更新传输已暂停".into(), ToString::to_string);
    io::Error::new(io::ErrorKind::Interrupted, reason)
}

pub(super) fn retire_members(media: &Media, manager: &DownloadManager) -> io::Result<()> {
    // 显式弃用可以取消已排空的续传任务；发布未对账的成员仍由原日志持有。
    for member in manager.game_members(media)? {
        let id = media.id_at(member)?;
        if manager.snapshot(id).map_err(download_error)?.phase == Phase::Paused {
            manager.cancel(id).map_err(download_error)?;
        }
    }
    manager.retire_update_members(media)
}
