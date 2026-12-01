//! 活动状态来自下载调度器；终态写入业务库，不必重新读取大文件或联网。
//! 页面的控制通过原生任务号执行，不复制暂停预算或取消意图。
//! 结算从共享活动表摘行，后续读取不再查询下载器。

use super::super::{Control, bounded};
use super::{DownloadJob, DownloadManager, KIND, Receipt, Store, TaskId, TaskSnapshot, destination};
use crate::server::download::{DownloadError, Integrity, Phase};
use rusqlite::params;
use std::{io, path::PathBuf};

// 公共协议不区分探测和退避；同一任务号上的继续操作仍用原生阶段判断。
fn phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Queued => "queued",
        Phase::Probing | Phase::Downloading | Phase::Backoff => "downloading",
        Phase::Verifying => "verifying",
        Phase::Publishing => "publishing",
        stopping => stopped_phase(stopping),
    }
}

fn stopped_phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Pausing => "pausing",
        Phase::Paused => "paused",
        Phase::Cancelling => "cancelling",
        settled => settled_phase(settled),
    }
}

// 恢复冲突保留原生现场，但在公共下载中心与传输失败同为终态。
fn settled_phase(phase: Phase) -> &'static str {
    match phase {
        Phase::Cancelled => "cancelled",
        Phase::Completed => "complete",
        Phase::Failed | Phase::RecoveryConflict => "failed",
        _ => unreachable!("原生运行阶段由 phase 投影"),
    }
}

// 用户暂停仍归活动页，不能被清空历史吞掉。
pub(super) fn terminal(phase: &str) -> bool {
    matches!(phase, "complete" | "cancelled" | "failed")
}

impl Store {
    pub(in super::super) fn launcher_job(&mut self, manager: &DownloadManager, id: i64) -> io::Result<Option<DownloadJob>> {
        // 单项也可触发结算，窗口不必先打开下载中心轮询列表。
        self.find_launcher(id)?.map(|row| self.update_launcher(manager, row)).transpose()
    }

    pub(in super::super) fn control_launcher(
        &mut self,
        manager: &DownloadManager,
        id: i64,
        command: Control,
    ) -> io::Result<Option<DownloadJob>> {
        let Some(row) = self.find_launcher(id)? else { return Ok(None) };
        let path = destination(&self.root, id, &row.filename)?;
        let id = TaskId(id);
        let mut snapshot = manager.snapshot(id);
        let control_phase = snapshot.as_ref().ok().map(|task| phase(task.phase)).filter(|phase| !terminal(phase));
        // 保留公共阶段屏障；已停止的原生任务先写历史，再裁决迟到的命令。
        if let Some(phase) = control_phase
            && command.transition(phase, false)?.is_some()
        {
            snapshot = Ok(apply(manager, id, command)?);
        }
        let job = self.project_launcher((row, path), snapshot)?;
        if control_phase.is_none() {
            command.transition(&job.phase, false)?;
        }
        Ok(Some(job))
    }

    // 清空历史前先登记已经结束的原生任务；未结束的任务保持可见。
    // 传输完成时没有单独的业务工作线程；下一次查询负责持久化终态。
    pub(in super::super) fn sync_launchers(&mut self, manager: &DownloadManager) -> io::Result<()> {
        for row in self.launcher_active_rows(0, -1)? {
            let snapshot = manager.snapshot(TaskId(row.id));
            if snapshot.as_ref().is_ok_and(|task| !terminal(phase(task.phase))) {
                continue;
            }
            let path = destination(&self.root, row.id, &row.filename)?;
            self.project_launcher((row, path), snapshot)?;
        }
        Ok(())
    }

    pub(in super::super) fn active_launchers(&mut self, manager: &DownloadManager, cursor: Option<i64>) -> io::Result<Vec<DownloadJob>> {
        let mut active = Vec::new();
        let mut after = cursor.unwrap_or_default();
        while active.len() < 51 {
            let limit = 51 - active.len();
            let rows = self.launcher_active_rows(after, limit as i64)?;
            let exhausted = rows.len() < limit;
            // 首次观察时页内可能都是刚完成的任务；继续按游标而非条数查找。
            for row in rows {
                after = row.id;
                active.extend(self.active_launcher(manager, row)?);
            }
            if exhausted {
                break;
            }
        }
        Ok(active)
    }

    fn active_launcher(&mut self, manager: &DownloadManager, row: Receipt) -> io::Result<Option<DownloadJob>> {
        let job = self.update_launcher(manager, row)?;
        Ok((!terminal(&job.phase)).then_some(job))
    }

    fn launcher_active_rows(&mut self, after: i64, limit: i64) -> io::Result<Vec<Receipt>> {
        let sql = "SELECT record FROM download_tasks WHERE kind=?1 AND kind<>'game' AND job_id>?2 ORDER BY job_id LIMIT ?3";
        // 仅扫描未结算的索引；历史页不会为每条回执再次开文件。
        let mut statement = self.connection()?.prepare(sql).map_err(io::Error::other)?;
        let rows = statement.query_map(params![KIND, after, limit], Receipt::from_row).map_err(io::Error::other)?;
        rows.collect::<rusqlite::Result<_>>().map_err(io::Error::other)
    }

    pub(super) fn update_launcher(&mut self, manager: &DownloadManager, row: Receipt) -> io::Result<DownloadJob> {
        let id = row.id;
        let path = destination(&self.root, id, &row.filename)?;
        self.project_launcher((row, path), manager.snapshot(TaskId(id)))
    }

    pub(super) fn project_launcher(
        &mut self,
        (row, path): (Receipt, PathBuf),
        result: Result<TaskSnapshot, DownloadError>,
    ) -> io::Result<DownloadJob> {
        let task = match result {
            Ok(task) => task,
            // 提交前中断时没有可信下载请求，不能补造来源。
            Err(DownloadError::UnknownTask) => {
                return self.fail_launcher(row.project(path, "failed"), "上次启动器安装包下载未能入队，请重新提交。".into());
            }
            Err(error) => return Err(io::Error::other(error)),
        };
        let mut job = row.project(path, phase(task.phase));
        job.received = task.confirmed_bytes.max(task.staged_bytes);
        job.error = task.error.map(|error| error.to_string());
        if terminal(&job.phase) {
            return self.settle_snapshot(job, (task.integrity, task.total));
        }
        job.bytes_per_second = task.bytes_per_second;
        job.disk_write_bytes_per_second = Some(task.disk_write_bytes_per_second);
        job.eta_seconds = task.eta.map(|time| time.as_secs());
        Ok(job)
    }

    fn settle_snapshot(&mut self, mut job: DownloadJob, proof: (Option<Integrity>, Option<u64>)) -> io::Result<DownloadJob> {
        job.received = job.received.min(job.total.unwrap_or_default());
        // 原生完成必须同时证明发布长度及外部 SHA-256 一致。
        if job.phase == "complete" && proof != (Some(Integrity::Verified), job.total) {
            return self.fail_launcher(job, "启动器安装包没有通过完整性校验。".into());
        }
        self.finish_launcher(job)
    }

    pub(super) fn fail_launcher(&mut self, mut job: DownloadJob, error: String) -> io::Result<DownloadJob> {
        job.phase.clear();
        job.phase.push_str("failed");
        job.error = Some(error);
        self.finish_launcher(job)
    }

    // 只截断持久诊断，活动快照始终直接呈现下载器错误。
    fn finish_launcher(&mut self, mut job: DownloadJob) -> io::Result<DownloadJob> {
        if let Some(error) = &mut job.error {
            error.truncate(bounded(error).len());
        }
        self.settle_download(&job, || ())?;
        Ok(job)
    }
}

fn apply(manager: &DownloadManager, id: TaskId, command: Control) -> io::Result<TaskSnapshot> {
    // 控制直接复用 DownloadManager，其中恢复网络预算与暂停意图是同一提交。
    match command {
        Control::Pause => manager.pause(id),
        Control::Resume => manager.resume(id),
        Control::Cancel => manager.cancel(id),
    }
    .map_err(io::Error::other)
}
