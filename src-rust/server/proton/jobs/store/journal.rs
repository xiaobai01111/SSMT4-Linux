//! 缓存编号只用于定位。锁定目录后先比对任务标识和冻结版本，再读取独立的传输绑定。

use super::{DownloadJob, Job, Kind, TaskId};
use crate::server::{
    download,
    filesystem::open_existing,
    proton::{
        catalog,
        jobs::{publication, workspace::Binding},
        layout,
    },
    task_cache,
};
use rustix::fs::{AtFlags, unlinkat};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 持有锁的目录 FD 才能写日志；
// 路径仅用于验证它仍挂在预期位置。
pub(super) struct Journal {
    directory: File,
    path: PathBuf,
    pub(super) job: Job,
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "任务缓存标识、阶段或冻结版本无效")
}

impl Job {
    // 在阶段落盘之后提交运维事件，持久任务号也适用于重启后的诊断。
    pub(super) fn log_phase(&self, from: &str) {
        crate::logging::business::phase(self.kind.id(), (self.id, None), (from, &self.phase, self.error.as_deref()));
    }

    // 目录名、正文版本和工作区必须指向同一任务，不能仅凭一个文件名恢复。
    pub(super) fn validate(&self, id: i64) -> io::Result<()> {
        if self.id != id || !catalog::valid_id(&self.release_id) {
            return Err(invalid());
        }
        // 旧任务引用的失败父号必须早于这条日志。
        if self.retry_of.is_some_and(|failed| failed <= 0 || failed >= id) {
            return Err(invalid());
        }
        if let Some(r) = &self.release
            && (r.info.id != self.release_id || r.info.size > i64::MAX as u64)
        {
            return Err(invalid());
        }
        if let Some(name) = &self.work_name
            && (self.release.is_none() || name != &id.to_string())
        {
            return Err(invalid());
        }
        self.validate_phase()
    }

    fn validate_phase(&self) -> io::Result<()> {
        // 未冻结工作区不能进入安装阶段；
        // 停止交接中的诊断也必须与阶段一致。
        if self.phase != "paused" && (self.phase == "failed") != self.error.is_some() {
            return Err(invalid());
        }
        match self.phase.as_str() {
            "queued" | "paused" | "pausing" | "cancelling" | "downloading" | "cancelled" | "failed" => Ok(()),
            "verifying" | "extracting" | "publishing" if self.work_name.is_some() => Ok(()),
            _ => Err(invalid()),
        }
    }
}

impl Journal {
    // 缺目录或无日志可表示纯传输任务；
    // 损坏的日志不能等价于未接单。
    pub(super) fn find(root: &Path, id: i64) -> io::Result<Option<Self>> {
        match Self::load(root, id) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            result => result,
        }
    }

    fn load(root: &Path, id: i64) -> io::Result<Option<Self>> {
        // 两个进程可能同时看见发布收据；
        // 目录锁覆盖读改写直到结算或放弃。
        let (path, directory) = task_cache::open_task(root, id)?;
        directory.lock()?;
        let Some(job) = task_cache::load::<Job>(&directory, "job.json".as_ref())? else {
            return Ok(None);
        };
        job.validate(id)?;
        let held = Self { directory, path, job };
        held.attached()?;
        Ok(Some(held))
    }

    fn attached(&self) -> io::Result<()> {
        if layout::identity(&self.directory)? != layout::identity(&open_existing(&self.path)?)? {
            return Err(io::Error::other("任务目录已被替换，保留现场"));
        }
        Ok(())
    }

    // 重新检查目录身份，但写入始终锚定最初上锁的描述符。
    pub(super) fn save(&self) -> io::Result<()> {
        self.attached()?;
        self.job.validate(self.job.id)?;
        task_cache::save(&self.directory, "job.json".as_ref(), &self.job)
    }

    pub(super) fn publishes(&self, kind: Kind, release: &str) -> bool {
        self.job.kind == kind && self.job.release_id == release && self.job.phase == "publishing"
    }

    // 不把传输号镜像进 job.json；
    // 只从独立的传输记录读取绑定证明。
    fn bind(&mut self, root: &Path) -> io::Result<()> {
        let id = self.job.id;
        self.job.binding =
            download::transfer_binding(root, id)?.map(|(path, parent, archive)| Binding { id: TaskId(id), path, parent, archive });
        if self.job.binding.is_some() && self.job.work_name.is_none() {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn bound(mut self, root: &Path) -> io::Result<Job> {
        self.bind(root)?;
        Ok(self.job)
    }

    pub(super) fn public(self, root: &Path) -> io::Result<DownloadJob> {
        let job = self.bound(root)?;
        let (name, total) = job.display();
        let name = name.to_owned();
        let mut item = DownloadJob::new(
            (job.id, super::super::Subject::Component(job.kind.id().to_owned(), job.release_id)),
            job.phase,
            (name, total),
        );
        item.task = job.binding.map(|b| b.id);
        item.error = job.error;
        Ok(item)
    }

    // 业务事务已经提交；清理失败不得撤销历史或重新派工。未排空的冲突现场不动。
    pub(super) fn retire(mut self, root: &Path, complete: bool) {
        if let Err(e) = self.discard(root, complete) {
            crate::logging::business::recovery("download", Some(self.job.id), &e.to_string());
        }
    }

    fn discard(&mut self, root: &Path, complete: bool) -> io::Result<()> {
        self.attached()?;
        self.clean_payload(root, complete)?;
        if !download::discard_finished(root, self.job.id)? {
            return Ok(());
        }
        self.attached()?;
        // 先释放传输日志，最后解绑 job.json，掉电时才有重放清理所需的归属记录。
        task_cache::remove_at(&self.directory, "job.json")?;
        self.remove_empty(root)
    }

    // 用户附加文件及未能证明的归档绝不递归清理。
    fn remove_empty(&self, root: &Path) -> io::Result<()> {
        let parent = open_existing(root)?;
        self.attached()?;
        match unlinkat(&parent, self.job.id.to_string().as_str(), AtFlags::REMOVEDIR) {
            Ok(()) => parent.sync_all(),
            Err(rustix::io::Errno::NOTEMPTY | rustix::io::Errno::NOENT) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    fn clean_payload(&mut self, root: &Path, complete: bool) -> io::Result<()> {
        let cancelled = self.job.phase == "cancelled" && self.job.work_name.is_some();
        if !complete && !cancelled {
            return Ok(());
        }
        self.bind(root)?;
        // 停止意图可能晚于传输改名；没有归档发布凭据时不动尚未交接的正文。
        match self.job.binding.as_ref() {
            Some(b) if b.archive.is_some() => (),
            Some(_) if complete => {
                return Err(io::Error::other("已安装任务的归档传输尚无完成凭据"));
            }
            None if complete => (),
            _ => return Ok(()),
        }
        publication::cleanup(&self.job)
    }
}
