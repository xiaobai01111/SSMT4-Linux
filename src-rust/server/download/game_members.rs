//! 私有下载只接收父任务的冻结计划，不向公共下载入口开放缓存目标。

use super::{
    DownloadError, DownloadManager, DownloadSpec, TaskId,
    recovery::TransferJournal,
    storage::{Target, identity},
};
use crate::server::game_install::transfer::{Disposition, Frozen};
use std::{fs::File, io, path::Path};

/// 父任务冻结序号、来源和目的地；调度器只以此凭据登记和恢复传输。
pub(crate) trait MemberPlan {
    fn root(&self) -> &Path;
    fn parent(&self) -> i64;
    fn digest(&self) -> &str;
    // 即使缓存中已有同名目录，也不能为越界序号生成有效传输号。
    fn id_at(&self, index: usize) -> io::Result<TaskId>;
    // 恢复和退役只打开已有目的地；缺失目录不能由日志反向重建。
    fn destination(&self, index: usize, create: bool) -> io::Result<File>;
    fn spec(&self, index: usize) -> io::Result<DownloadSpec>;
    fn disposition(&self) -> io::Result<Disposition>;
    // 标记导入器的来源策略及发布证明，不从 URL 或后缀推断所属业务。
    fn is_migoto(&self) -> bool {
        false
    }
    fn is_external_update(&self) -> bool {
        false
    }
}

impl MemberPlan for Frozen {
    fn root(&self) -> &Path {
        self.root()
    }
    fn parent(&self) -> i64 {
        self.parent()
    }
    fn digest(&self) -> &str {
        self.digest()
    }
    fn id_at(&self, index: usize) -> io::Result<TaskId> {
        self.id_at(index)
    }
    fn destination(&self, index: usize, create: bool) -> io::Result<File> {
        self.destination(index, create)
    }
    fn spec(&self, index: usize) -> io::Result<DownloadSpec> {
        self.spec(index)
    }
    fn disposition(&self) -> io::Result<Disposition> {
        self.disposition()
    }
}

// 私有下载与普通下载共享同一个排队临界区；
// 只有持有父目录的业务工人可写入任务缓存。
#[derive(Clone, Copy)]
pub(super) enum Submitter<'a> {
    External,
    Version((i64, &'a str), &'a File),
    Launcher(TaskId, &'a File),
    Member((&'a dyn MemberPlan, usize), &'a File),
}

impl Submitter<'_> {
    pub(super) fn check(self, parent: super::storage::Identity) -> io::Result<()> {
        let pinned = match self {
            Self::External => return Ok(()),
            Self::Version(_, p) | Self::Launcher(_, p) | Self::Member(_, p) => p,
        };
        if identity(pinned)? != parent {
            return Err(io::Error::other("预留下载目标前任务目录已被替换"));
        }
        Ok(())
    }

    pub(super) fn reserve(self, db: &TransferJournal, target: &Target, spec: &DownloadSpec) -> io::Result<TaskId> {
        // 版本归档沿用单一 archive 的旧授权；
        // 多成员父任务必须使用独立序号。
        match self {
            Self::External => db.reserve(target, spec, None),
            Self::Version(owner, _) => db.reserve(target, spec, Some(owner)),
            Self::Launcher(id, _) => db.reserve_launcher(id, target, spec),
            Self::Member(member, _) => db.reserve_member(member, target, spec),
        }
    }
}

pub(super) fn check_digest(spec: &DownloadSpec) -> io::Result<()> {
    if spec.md5.is_some() && (spec.sha256.is_some() || spec.chunks.is_some()) {
        return Err(super::invalid("官方 MD5 与 SHA-256 分块或整包证明不能混用"));
    }
    Ok(())
}

impl DownloadManager {
    pub(crate) fn submit_game_member(&self, frozen: &dyn MemberPlan, index: usize, parent: &File) -> Result<TaskId, DownloadError> {
        self.scheduler.submit(frozen.spec(index)?, Submitter::Member((frozen, index), parent))
    }

    // 完成与已验证是不同的状态。
    // 游戏由业务层复核恢复的外部摘要；导入器附件由传输层复核发布摘要。
    pub(crate) fn game_member_proof(&self, frozen: &dyn MemberPlan, index: usize, file: &File) -> io::Result<bool> {
        self.scheduler.journal()?.member_proof(frozen, index, file)
    }

    // 只列出已提交的传输日志，冻结而未派发的成员不参与排空。
    pub(crate) fn game_members(&self, frozen: &dyn MemberPlan) -> io::Result<Vec<usize>> {
        self.scheduler.journal()?.registered_members(frozen)
    }

    // 调用者先提交父任务的终态历史，再清理已排空且可确权的文件。
    pub(crate) fn retire_migoto_members(&self, frozen: &dyn MemberPlan) -> io::Result<()> {
        self.scheduler.retire_private_members(frozen)
    }

    // 外部更新成功或显式弃用后，沿用同一套子记录和介质确权规则。
    pub(crate) fn retire_update_members(&self, frozen: &dyn MemberPlan) -> io::Result<()> {
        self.scheduler.retire_private_members(frozen)
    }
}
