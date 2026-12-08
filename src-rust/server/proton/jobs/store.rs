//! 单宿主受下载服务锁保护；独立 CLI 只在持类别锁时结清已经发布的安装。
//! 短期任务目录锁只包住单次读改写，不跨网络、类别锁获取或写入者排空。

mod cache_scan;
pub(super) mod history;
mod journal;
mod publication;
mod remote_actions;
mod remote_mod;
pub(super) use remote_mod::Progress;
#[cfg(test)]
mod tests;
pub(crate) use cache_scan::{cache_release, cache_scan};
pub(in crate::server::proton) use publication::{complete_publication, require_publication};

use super::{DownloadJob, Job, Kind, Release, TaskId};
use crate::server::{database::Database, task_cache};
use journal::Journal;
use rusqlite::Connection;
use std::{collections::HashSet, io, path::PathBuf};

pub(super) struct Store {
    db: Database,
    // 清空只有当前下载宿主能提交，独立结算者不推进这个世代。
    history_revision: i64,
    pub(super) root: PathBuf,
    // 仅本轮确证过归属的停止任务可读取传输器的内存快照；历史本身不保存进度。
    stopped_transfers: HashSet<i64>,
    pub(super) remote: remote_mod::Runtime,
}

fn changed() -> io::Error {
    io::Error::other("下载任务状态已变化")
}

impl Store {
    pub(super) fn for_user() -> io::Result<Self> {
        let _layout = crate::server::filesystem::locations::writer_session()?;
        crate::server::filesystem::UserDirs::current()?.open_data_dir()?;
        let db = super::super::database()?;
        let history_revision = history::revision(db.read_connection().map_err(io::Error::other)?).map_err(io::Error::other)?;
        Ok(Self { db, history_revision, root: task_cache::root()?, stopped_transfers: HashSet::new(), remote: Default::default() })
    }

    // job.json 已同步后才保存公开阶段，派工仍以持锁原件为准。
    fn note_phase(&self, job: &Job) -> io::Result<()> {
        let frame = crate::server::task_progress::Frame {
            phase: &job.phase,
            total: job.display().1,
            error: job.error.as_deref(),
            ..Default::default()
        };
        frame.save(&self.db, job.id, true)
    }

    pub(super) fn sample(&self, id: i64, frame: crate::server::task_progress::Frame<'_>, force: bool) -> io::Result<()> {
        frame.save(&self.db, id, force)
    }

    // 单项详情同时用于暂停后回看；
    // 旧宿主没有阶段样本时保留原有快照。
    pub(super) fn history(&self, row: &mut DownloadJob) -> io::Result<()> {
        let stages = crate::server::task_progress::history(&self.db, row.job_id)?;
        if row.received == 0 {
            row.received = stages.iter().rev().find_map(|s| s.received).and_then(|n| u64::try_from(n).ok()).unwrap_or(0);
        }
        row.stage_history = stages;
        Ok(())
    }

    pub(super) fn connection(&mut self) -> io::Result<&mut Connection> {
        self.db.connection().map_err(io::Error::other)
    }

    // 已结算的行即使遇到损坏的遗留文件也可读取；损坏的活动任务则必须报告。
    fn journal(&mut self, id: i64) -> io::Result<Option<Journal>> {
        match Journal::find(&self.root, id) {
            Ok(journal) => Ok(journal),
            Err(e) if history::lookup(self.connection()?, id)?.is_some() => {
                crate::logging::business::recovery("download", Some(id), &e.to_string());
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    // 历史提交是唯一的结算点。若随后的缓存清理被强杀，重放只清理，不再派发。
    fn active(&mut self, id: i64) -> io::Result<Option<Journal>> {
        let Some(held) = self.journal(id)? else {
            return Ok(None);
        };
        if let Some(done) = history::lookup(self.connection()?, id)? {
            self.retire_recorded(held, &done);
            return Ok(None);
        }
        if matches!(held.job.phase.as_str(), "cancelled" | "failed") {
            self.finish_stop(held)?;
            return Ok(None);
        }
        Ok(Some(held))
    }

    fn retire_recorded(&self, held: Journal, done: &DownloadJob) {
        let complete = done.phase == "complete";
        let expected = if complete { "publishing" } else { &done.phase };
        if done.component(held.job.kind, &held.job.release_id) && held.job.phase == expected {
            held.retire(&self.root, complete);
        } else {
            crate::logging::business::recovery("download", Some(held.job.id), "缓存与已提交历史不符，保留现场");
        }
    }

    fn required(&mut self, id: i64) -> io::Result<Journal> {
        self.active(id)?.ok_or_else(changed)
    }

    // 按未结束的类别和版本去重。独占服务锁保证查重与分配之间不会有另一个下单宿主。
    // 强杀在分配与写日志之间时，空目录没有版本意图，查重不能认领该编号。
    pub(super) fn enqueue(&mut self, kind: Kind, release: &str) -> io::Result<i64> {
        for id in task_cache::entries(&self.root)? {
            let Some(existing) = self.active(id)? else {
                continue;
            };
            if existing.job.kind == kind && existing.job.release_id == release {
                return Ok(id);
            }
        }
        // 分配器先持久化高水位并创建目录，崩溃最多留下一个空号。
        let db = self.db.read_connection().map_err(io::Error::other)?;
        let id = task_cache::allocate_after(&self.root, history::high_water(db)?, db)?;
        let job = Job {
            id,
            kind,
            release_id: release.into(),
            phase: "queued".into(),
            release: None,
            binding: None,
            work_name: None,
            error: None,
            // 新任务独立入队，旧任务保留日志中记录的来源。
            retry_of: None,
        };
        task_cache::write_json(&task_cache::task_dir(&self.root, id)?, "job.json", &job)?;
        self.note_phase(&job)?;
        crate::logging::business::phase(kind.directory(), (id, None), ("new", "queued", None));
        Ok(id)
    }

    pub(super) fn next(&mut self, kind: Kind) -> io::Result<Option<Job>> {
        // entries 已按编号排序；之前占槽的任务先恢复，否则选最早排队的一项。
        let mut queued = None;
        for id in task_cache::entries(&self.root)? {
            let Some(held) = self.active(id)? else {
                continue;
            };
            if held.job.kind != kind || held.job.phase == "paused" {
                continue;
            }
            if held.job.phase != "queued" {
                return held.bound(&self.root).map(Some);
            }
            if queued.is_none() {
                queued = Some(held.bound(&self.root)?);
            }
        }
        Ok(queued)
    }

    // 只给本次正在发布的任务返回工作区凭据，不凭收据上的旧编号认领缓存。
    pub(super) fn publishing(&mut self, kind: Kind, release: &str, id: i64) -> io::Result<Option<Job>> {
        self.active(id)?.filter(|j| j.publishes(kind, release)).map(|j| j.bound(&self.root)).transpose()
    }

    // 终态只返回业务阶段，不再把控制命令送给历史传输。
    pub(super) fn state(&mut self, id: i64) -> io::Result<(String, Option<TaskId>)> {
        if let Some(held) = self.active(id)? {
            let job = held.bound(&self.root)?;
            return Ok((job.phase, job.binding.map(|b| b.id)));
        }
        Ok((self.terminal(id)?.phase, None))
    }

    pub(super) fn phase(&mut self, id: i64, phase: &str) -> io::Result<()> {
        let mut held = self.required(id)?;
        // 安装恢复允许重新校验，但暂停与取消不能通过这条通路越过交接。
        if phase == "cancelled" {
            return self.terminalize(held, phase, None);
        }
        if phase == "verifying" && !matches!(held.job.phase.as_str(), "downloading" | "verifying" | "extracting" | "publishing") {
            return Err(changed());
        }
        let previous = std::mem::take(&mut held.job.phase);
        held.job.phase.push_str(phase);
        held.job.error = None;
        held.save()?;
        self.note_phase(&held.job)?;
        held.job.log_phase(&previous);
        Ok(())
    }

    // 父任务没有传输绑定时也可能在解析版本时断网，原因和暂停阶段须一次落盘。
    pub(super) fn pause_network(&mut self, id: i64, reason: String) -> io::Result<()> {
        let mut held = self.required(id)?;
        if held.job.phase != "downloading" {
            return Err(changed());
        }
        let previous = std::mem::replace(&mut held.job.phase, "paused".into());
        held.job.error = Some(reason);
        held.save()?;
        self.note_phase(&held.job)?;
        held.job.log_phase(&previous);
        Ok(())
    }

    pub(super) fn fail(&mut self, id: i64, error: &str) -> io::Result<()> {
        let held = self.required(id)?;
        self.terminalize(held, "failed", Some(super::bounded(error)))
    }

    fn terminalize(&mut self, mut held: Journal, phase: &str, error: Option<&str>) -> io::Result<()> {
        // 在单独的业务事务前先固定停止意图；
        // 断电不会让仍占目标的传输按旧意图启动。
        let previous = std::mem::replace(&mut held.job.phase, phase.into());
        held.job.error = error.map(str::to_owned);
        held.save()?;
        held.job.log_phase(&previous);
        self.finish_stop(held)
    }

    fn finish_stop(&mut self, held: Journal) -> io::Result<()> {
        let job = &held.job;
        // 终态阶段、关联和回执由同一个事务提交。提交前失败保留停止日志，下一次只重放结算。
        self.db.write_transaction(|tx| Ok(history::insert(tx, job, (&job.phase, job.error.as_deref()))?)).map_err(io::Error::other)?;
        // 仅已核实的绑定进入本轮计量集合；
        // 不可信或缺失的缓存不影响历史结算。
        if job.work_name.is_some() && matches!(crate::server::download::transfer_binding(&self.root, job.id), Ok(Some(_))) {
            self.stopped_transfers.insert(job.id);
        }
        held.retire(&self.root, false);
        // 只有首次写入停止历史才触发，轮询时重放旧历史不重复登记。
        crate::server::cache_management::settled(crate::server::cache_management::Source::Proton);
        Ok(())
    }

    // 只在首次解析成功时冻结附件；
    // 继续及重启必须使用同一份清单。
    pub(super) fn freeze(&mut self, id: i64, release: Release) -> io::Result<Release> {
        let mut held = self.required(id)?;
        if held.job.phase != "downloading" || held.job.release.is_some() {
            return Err(changed());
        }
        held.job.release = Some(release);
        held.save()?;
        held.job.release.take().ok_or_else(changed)
    }

    // 工作目录名只接受当前编号，不允许上层把另一个任务的正文绑定到这里。
    pub(super) fn work(&mut self, id: i64, name: &str) -> io::Result<()> {
        let mut held = self.required(id)?;
        if held.job.phase != "downloading" || held.job.release.is_none() || name != id.to_string() {
            return Err(changed());
        }
        if held.job.work_name.as_deref() == Some(name) {
            return Ok(());
        }
        held.job.work_name = Some(name.into());
        held.save()
    }

    fn terminal(&mut self, id: i64) -> io::Result<DownloadJob> {
        let mut job =
            history::lookup(self.connection()?, id)?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "没有这个下载任务"))?;
        self.locate_download(&mut job)?;
        self.measure_stopped(&mut job);
        Ok(job)
    }

    fn measure_stopped(&self, job: &mut DownloadJob) {
        if self.stopped_transfers.contains(&job.job_id) {
            job.task = Some(TaskId(job.job_id));
        }
    }

    // 独立 CLI 可在两次查询之间结算；
    // 以任务锁内重读的日志或持久历史为准。
    pub(super) fn public(&mut self, id: i64) -> io::Result<DownloadJob> {
        match self.active(id)? {
            Some(held) => held.public(&self.root),
            None => self.terminal(id),
        }
    }

    pub(super) fn clear_history(&mut self) -> io::Result<()> {
        // 与组件及游戏结算按提交顺序串行；
        // 删除全部可见行，不以编号上界猜测结算先后。
        let before = self.history_revision;
        let after = before.checked_add(1).ok_or_else(|| io::Error::other("下载历史世代已达上限"))?;
        self.db
            .write_transaction(|tx| {
                tx.execute_batch("DELETE FROM visible_install_history")?;
                let changed =
                    tx.execute("UPDATE download_history_state SET revision=?2 WHERE singleton=1 AND revision=?1", (before, after))?;
                if changed != 1 {
                    return Err(io::Error::other("下载历史源前态与可信版本不符").into());
                }
                Ok(())
            })
            .map_err(io::Error::other)?;
        // SQLite 提交失败不会推进宿主世代；恢复后仍可重试同一操作。
        self.history_revision = after;
        Ok(())
    }

    pub(super) fn history_page(&mut self, cursor: Option<i64>) -> io::Result<(Vec<DownloadJob>, i64)> {
        let (mut page, revision) = history::page(self.connection()?, cursor).map_err(io::Error::other)?;
        for item in &mut page {
            self.locate_download(item)?;
            self.measure_stopped(item);
        }
        Ok((page, revision))
    }

    // 活动文件可能在翻页期间结束，以编号为游标而非数组下标。
    pub(super) fn active_page(&mut self, cursor: Option<i64>) -> io::Result<Vec<DownloadJob>> {
        let mut items = Vec::new();
        let ids = task_cache::entries(&self.root)?;
        let start = cursor.map_or(0, |after| ids.partition_point(|id| *id <= after));
        for &id in &ids[start..] {
            if let Some(held) = self.active(id)? {
                items.push(held.public(&self.root)?);
            }
            if items.len() == 51 {
                break;
            }
        }
        Ok(items)
    }
}
