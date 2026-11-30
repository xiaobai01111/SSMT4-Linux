//! 每个安装任务只在分配时确定的缓存目录提交传输。暂停和恢复不能认领其他任务的包。

use super::{Center, Job};
use crate::server::{
    download::TaskId,
    proton::{catalog::Release, install::Work, library::Library},
};
use std::io;

/// 只有本次亲自提交的任务可以尝试复用内存中的下载摘要凭据。
pub(super) struct Source {
    pub(super) id: TaskId,
    pub(super) submitted: bool,
}

// 控制赢得裁决时不交出 Work，调用方据此放弃后续安装而非记录下载错误。
type Selection<'a> = Option<(Work<'a>, Source)>;

/// 在已固定的组件库内，工作目录和下载约束总是来自同一个冻结版本。
pub(super) struct Package<'a> {
    pub(super) library: &'a Library,
    pub(super) release: &'a Release,
}

impl Center<'_> {
    pub(super) fn acquire<'a>(&self, job: &Job, package: &Package<'a>) -> io::Result<Selection<'a>> {
        if let Some(binding) = &job.binding {
            // 账本已经绑定 TaskId 时禁止按路径另找传输或再次下单。
            let work = job.saved_work(package)?;
            return Ok(Some((work, Source { id: binding.id, submitted: false })));
        }
        let work = job.workspace(package.library)?;
        let spec = package.release.download_spec(&work.target);
        let mut store = self.ledger()?;
        if !self.may_download(&mut store, job.id)? {
            return Ok(None);
        }
        // 先记录唯一的数字目录，下载器再将绑定与目标身份持久化；强杀后仍可定位同一任务。
        store.work(job.id, &job.id.to_string())?;
        let id = self.manager.submit_job(spec, (job.id, job.kind.directory()), &work.private.directory).map_err(io::Error::other)?;
        Ok(Some((work, Source { id, submitted: true })))
    }
}
