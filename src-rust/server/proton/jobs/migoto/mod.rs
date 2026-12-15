//! 资源包和兼容层共享任务编号、控制与历史；部署仍由 3DMigoto 管理页单独发起。

#[cfg(test)]
mod tests;
mod worker;

use super::{Center, Control, DownloadJob, Store, Subject, bounded};
use crate::logging::{Event, Level};
use crate::server::{
    download::{DownloadError, MemberPlan, Phase, TaskSnapshot},
    filesystem::UserDirs,
    game_install::registry::database_floor,
    migoto::{downloads::Frozen, packages},
    task_cache,
    task_progress::Frame,
};
use std::{io, path::Path};

// 前端按来源和标签查任务；不同导入器可以发布同名标签。
fn key(job: &Frozen) -> String {
    let (source, version) = job.key();
    format!("{source}:{version}")
}

// 缓存里的阶段可能早于终态回执；只有未提交历史的任务仍能接收控制。
fn active(store: &mut Store, id: i64) -> io::Result<Option<Frozen>> {
    let Some(job) = Frozen::find(&store.root, id)? else { return Ok(None) };
    if !job.matches_history(store.connection()?)? {
        return Ok(Some(job));
    }
    Ok(None)
}

fn scan(store: &mut Store, cursor: Option<i64>, mut visit: impl FnMut(Frozen) -> io::Result<bool>) -> io::Result<()> {
    // 共用父编号顺序；每个来源只交付合并所需的前 N 项。
    let ids = task_cache::entries(&store.root)?;
    let start = ids.partition_point(|id| cursor.is_some_and(|after| *id <= after));
    for &id in &ids[start..] {
        if let Some(job) = active(store, id)?
            && !visit(job)?
        {
            break;
        }
    }
    Ok(())
}

// 查重与编号分配共用账本锁，多个窗口不能为同一资源重复派工。
fn matching_active(store: &mut Store, key: (&str, &str)) -> io::Result<Option<Frozen>> {
    let mut existing = None;
    scan(store, None, |job| {
        if job.key() == key {
            existing = Some(job);
        }
        Ok(existing.is_none())
    })?;
    Ok(existing)
}

impl Center<'_> {
    pub(in super::super) fn enqueue_migoto(&self, source: &str, version: &str) -> io::Result<DownloadJob> {
        let dirs = UserDirs::current()?;
        let data = dirs.data_dir();
        // 页面只能提交标识；网络地址和待交付附件由宿主冻结。
        let probe = packages::requested_install(&data, source, version)?;
        self.enqueue_migoto_checked(&data, (source, version), probe)
    }

    fn enqueue_migoto_checked(
        &self,
        data: &Path,
        key: (&str, &str),
        (mut installed, selected): (bool, packages::PackageSource),
    ) -> io::Result<DownloadJob> {
        loop {
            let mut store = self.ledger()?;
            self.accepting()?;
            if let Some(job) = matching_active(&mut store, key)? {
                job.check_reuse(&selected)?;
                return self.migoto_snapshot(&job);
            }
            if installed || !packages::receipt_present(data, key)? {
                return self.register_migoto(&mut store, key, (installed, selected));
            }
            // 首次读盘后任务可能已发布并结算。看到新收据后先归还账本，再复核正文。
            drop(store);
            installed = packages::selected_installed(data, &selected, key.1)?;
        }
    }

    fn register_migoto(
        &self,
        store: &mut Store,
        (source, version): (&str, &str),
        (installed, selected): (bool, packages::PackageSource),
    ) -> io::Result<DownloadJob> {
        // 接入前已下载的版本没有任务号；首次操作只登记历史，不重新传输。
        if installed && let Some(row) = store.completed_download("migoto", &format!("{source}:{version}"))? {
            return Ok(row);
        }
        let root = store.root.clone();
        let db = store.connection()?;
        let id = task_cache::allocate_after(&root, database_floor(db)?, db)?;
        let job = Frozen::new_queued(&root, id, (selected, version))?;
        if installed {
            return self.settle_migoto(store, &job, "complete");
        }
        // 阶段使用全局账本，离开设置页仍能查看或控制。
        self.sample_migoto(store, &job, true)?;
        self.wake.notify_all();
        self.migoto_snapshot(&job)
    }

    pub(super) fn migoto_job(&self, store: &mut Store, id: i64) -> io::Result<Option<DownloadJob>> {
        active(store, id)?.map(|job| self.migoto_snapshot(&job)).transpose()
    }

    pub(super) fn migoto_page(&self, store: &mut Store, cursor: Option<i64>) -> io::Result<Vec<DownloadJob>> {
        let mut items = Vec::new();
        scan(store, cursor, |job| {
            items.push(self.migoto_snapshot(&job)?);
            Ok(items.len() < 51)
        })?;
        Ok(items)
    }

    // 共用版本任务的阶段屏障；校验开始后不能从另一窗口中断发布。
    pub(super) fn control_migoto(&self, store: &mut Store, id: i64, control: Control) -> io::Result<Option<DownloadJob>> {
        let Some(mut job) = active(store, id)? else { return Ok(None) };
        self.accepting()?;
        let previous = job.phase().to_owned();
        let Some(next) = control.transition(&previous, job.package().is_some())? else {
            return self.migoto_snapshot(&job).map(Some);
        };
        if next == "queued" {
            self.ack_migoto_network(&job)?;
        }
        // 先写入父意图；重启时子传输不会抢在它前面联网。
        if next == "cancelled" {
            return self.settle_migoto(store, &job, next).map(Some);
        }
        self.set_migoto_phase(store, &mut job, (next, None))?;
        // 从未占槽的请求也可能有暂停前的子日志，逐一确认后才能结算。
        if matches!(previous.as_str(), "queued" | "paused")
            && matches!(next, "pausing" | "cancelling")
            && self.drain_migoto_job(store, &mut job)?
            && next == "cancelling"
        {
            return store.public(id).map(Some);
        }
        self.migoto_snapshot(&job).map(Some)
    }

    // 这里只清除网络暂停预算；新请求必须等父工人接管队列。
    fn ack_migoto_network(&self, job: &Frozen) -> io::Result<()> {
        for task in self.migoto_transfers(job)?.into_iter().flatten() {
            if matches!(task.error.as_deref(), Some(DownloadError::NetworkPaused(_))) {
                self.manager.ack_network_pause(task.id).map_err(io::Error::other)?;
            }
        }
        Ok(())
    }

    // 内部编号只从同一个父范围的提交点解析，不能用相邻任务号猜测。
    fn migoto_transfers(&self, job: &Frozen) -> io::Result<Vec<Option<TaskSnapshot>>> {
        let count = job.package().map_or(0, |plan| plan.members());
        let mut slots = vec![None; count];
        if job.package().is_some() {
            for index in self.manager.game_members(job)? {
                let id = job.id_at(index)?;
                slots[index] = Some(self.manager.snapshot(id).map_err(io::Error::other)?);
            }
        }
        Ok(slots)
    }

    // 各附件终态字节仍参与汇总，瞬时速率只取当前写入的一项。
    // 接入前的缓存没有冻结计划，其总量维持未知，不伪造传输计量。
    fn migoto_snapshot(&self, job: &Frozen) -> io::Result<DownloadJob> {
        let (source, version) = job.key();
        let total = job.package().map(packages::PackagePlan::total);
        let mut row = DownloadJob::new((job.id(), Subject::Migoto(key(job))), job.phase().into(), (format!("{source} {version}"), total));
        row.error = job.error().map(str::to_owned);
        for task in self.migoto_transfers(job)?.into_iter().flatten() {
            // 已确认的范围和当前顺序前缀不是可相加的两个量。
            row.received += task.confirmed_bytes.max(task.staged_bytes);
            if job.phase() == "downloading" && task.phase != Phase::Completed {
                row.bytes_per_second = task.bytes_per_second;
                row.disk_write_bytes_per_second = Some(task.disk_write_bytes_per_second);
            }
        }
        if let Some(total) = row.total {
            row.received = row.received.min(total);
            row.eta_seconds = total.saturating_sub(row.received).checked_div(row.bytes_per_second);
        }
        Ok(row)
    }

    // 阶段样本供历史展示和诊断，不授权下载器恢复已发布的正文。
    fn sample_migoto(&self, store: &Store, job: &Frozen, force: bool) -> io::Result<()> {
        let row = self.migoto_snapshot(job)?;
        store.sample(
            job.id(),
            Frame { phase: &row.phase, received: Some(row.received), total: row.total, error: row.error.as_deref(), ..Frame::default() },
            force,
        )
    }

    // 异常文本可能含上游响应，不允许单笔记录耗尽 IPC 帧。
    fn set_migoto_phase(&self, store: &Store, job: &mut Frozen, (phase, error): (&str, Option<&str>)) -> io::Result<()> {
        job.transition(phase, error.map(bounded))?;
        self.wake.notify_all();
        self.sample_migoto(store, job, true)
    }

    // 只有发布成功或控制已排空才提交终态，与显示阶段分开。
    fn settle_migoto(&self, store: &mut Store, job: &Frozen, phase: &str) -> io::Result<DownloadJob> {
        let mut row = self.migoto_snapshot(job)?;
        row.phase = phase.into();
        if phase == "complete" {
            row.received = row.total.unwrap_or(row.received);
        }
        // 回执先提交；清理中断后只重放退役，不再次下载或发布。
        store.settle_download(&row, || self.retire_migoto(job))?;
        if phase == "failed" {
            // 单行日志不单列任务字段，正文也保留任务号；历史提交失败时不提前报告。
            let id = job.id();
            let mut event = Event::new(Level::Error, ("migoto", "install_failed"), &format!("3DMigoto 任务 {id} 安装失败")).with_task(id);
            event.phase = Some(phase.into());
            event.cause = row.error.clone();
            event.record();
        }
        Ok(row)
    }

    // 子传输未停止时保留父任务的 pausing 或 cancelling 阶段。
    fn drain_migoto(&self, job: &Frozen, cancel: bool) -> io::Result<bool> {
        let mut drained = true;
        for task in self.migoto_transfers(job)?.into_iter().flatten() {
            // Failed 和 RecoveryConflict 已没有写入者；冲突留给收尾的归属校验。
            if !matches!(task.phase, Phase::Failed | Phase::RecoveryConflict | Phase::Cancelled) {
                drained &= self.stop_transfer(task.id, cancel)?;
            }
        }
        Ok(drained)
    }
}
