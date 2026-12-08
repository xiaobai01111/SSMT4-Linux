//! 各类组件共享任务缓存，
//! 只有业务回执和原传输或解包身份能释放其中的对象。

mod release;
mod settlement;
mod tree;
pub(crate) use release::cache_release;

use super::{Job, history};
use crate::server::{
    cache_management::{Claim, Inventory, Owner, Reason, Source, Stamp, Usage},
    download::CacheTransfer,
    filesystem::{open_existing, storage_volume},
    proton::{
        install::Private,
        stage::{self, Proof},
    },
    task_cache,
};
use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
};

// 持有任务日志及工作区的句柄，后续观察沿用相同的目录身份。
struct Component {
    job: Job,
    file: File,
    workspace: Private,
}

pub(crate) fn cache_scan(root: &Path, id: i64, out: &mut Inventory) -> io::Result<()> {
    let Some(component) = Component::load(root, id)? else {
        return Ok(());
    };
    let start = out.entries.len();
    let result = component.visit(root, out);
    // 晚发现的断点或对象冲突也使本次任务的清理资格失效。
    if result.is_err() {
        for entry in out.entries[start..].iter_mut().filter(|entry| matches!(entry.claim.usage, Usage::Released(_))) {
            entry.claim.usage = Usage::RecoveryRequired;
            entry.claim.reason = reason(Usage::RecoveryRequired);
        }
    }
    result
}

impl Component {
    // 任务编号仅用于定位原登记目录。
    fn load(root: &Path, id: i64) -> io::Result<Option<Self>> {
        Self::from_directory(task_cache::open_task(root, id)?, id)
    }

    fn from_directory((path, directory): (PathBuf, File), id: i64) -> io::Result<Option<Self>> {
        let Some(file) = task_cache::open_record(&directory, "job.json".as_ref())? else {
            return Ok(None);
        };
        // 编号目录也可能属于普通下载或游戏，
        // 业务文件必须先匹配当前任务。
        let job: Job = serde_json::from_reader(BufReader::new(&file))?;
        job.validate(id)?;
        Ok(Some(Self { workspace: Private { directory, path, kind: job.kind }, file, job }))
    }

    fn visit(&self, root: &Path, out: &mut Inventory) -> io::Result<()> {
        let usage = settlement::usage((&self.job, &self.file), root, out);
        self.observe(out, (self.workspace.path.join("job.json"), &self.file), ("job", preserve_log(usage)))?;
        // 先核对所有归属凭据，再决定是否让任何正文可选。
        // 此调用不会重放组件结算。
        let (transfer, stage) =
            (CacheTransfer::component((&self.workspace.path, &self.workspace.directory), self.job.id)?, stage::inspect(&self.workspace)?);
        // 传输仍有写者或恢复冲突时，
        // SQLite 终态也不能释放该归档。
        let usage = if transfer.as_ref().is_some_and(CacheTransfer::holds_target) && matches!(usage, Usage::Released(_)) {
            Usage::RecoveryRequired
        } else {
            usage
        };
        self.visit_stage(out, stage.as_ref(), usage)?;
        self.visit_archive(out, (transfer.as_ref(), stage.as_ref().map(|(_, proof)| proof)), usage)?;
        self.visit_transfer(out, transfer.as_ref(), usage)
    }

    fn visit_stage(&self, out: &mut Inventory, stage: Option<&(File, Proof)>, usage: Usage) -> io::Result<()> {
        let Some((file, proof)) = stage else {
            return Ok(());
        };
        self.observe(out, (self.workspace.path.join(stage::JOURNAL), file), ("stage", preserve_log(usage)))?;
        let Some((path, held)) = proof.cache_tree(&self.workspace)? else {
            return Ok(());
        };
        // 发布会移出整棵平铺树或唯一包装的正文子树。
        // 未搬出的其他叶子没有逐件删除凭据。
        let usage = if matches!(usage, Usage::Released(_)) { Usage::Unknown } else { usage };
        tree::visit((&path, &held), |path, file| self.observe(out, (path, file), ("unpack", usage)))
    }

    fn visit_archive(&self, out: &mut Inventory, proofs: (Option<&CacheTransfer>, Option<&Proof>), usage: Usage) -> io::Result<()> {
        // 叶名始终相对于已固定的任务目录，
        // 外部已安装或导入的路径不参与解析。
        let Some(file) = task_cache::open_record(&self.workspace.directory, "archive".as_ref())? else {
            return Ok(());
        };
        let usage = self.archive_usage(&file, proofs, usage)?;
        self.observe(out, (self.workspace.path.join("archive"), &file), ("archive", usage))
    }

    fn archive_usage(&self, file: &File, (transfer, stage): (Option<&CacheTransfer>, Option<&Proof>), usage: Usage) -> io::Result<Usage> {
        if let Some(proof) = stage
            && !storage_volume::matches_packed(file, proof.archive)?
        {
            return Ok(Usage::Unknown);
        }
        // 传输还在时优先核对它，
        // 阶段凭据只在该日志已经结清时独立补足。
        let owned = match transfer {
            Some(proof) => proof.owns_archive(file)?,
            None => stage.is_some(),
        };
        if !owned {
            return Ok(Usage::Unknown);
        }
        // 终态残留罕见且可能被手工原地覆写。
        // 复用组件的 SHA-256/512 校验，不凭长度认领。
        if matches!(usage, Usage::Released(_)) && !self.unchanged_archive(file)? {
            return Ok(Usage::Unknown);
        }
        Ok(usage)
    }

    fn unchanged_archive(&self, file: &File) -> io::Result<bool> {
        let Some(release) = &self.job.release else {
            return Ok(false);
        };
        let stamp = Stamp::capture(file)?;
        Ok(release.checksum.matches(file, release.info.size, &|_| {})? && stamp == Stamp::capture(file)?)
    }

    fn visit_transfer(&self, out: &mut Inventory, transfer: Option<&CacheTransfer>, usage: Usage) -> io::Result<()> {
        let Some(transfer) = transfer else {
            return Ok(());
        };
        let key = format!("transfer-{}", transfer.generation());
        // 当前 transfer/request/retry 仍用于对账和认证剩余归档，
        // 先保留这些依赖。
        transfer.logs(|path, file| self.observe(out, (path, file), (&key, preserve_log(usage))))?;
        if let Some((path, held)) = transfer.staged_payload()? {
            self.observe(out, (path, &held), (&key, usage))?;
        }
        Ok(())
    }

    fn observe(&self, out: &mut Inventory, (path, file): (PathBuf, &File), (role, usage): (&str, Usage)) -> io::Result<()> {
        let relative = path.strip_prefix(&self.workspace.path).map_err(io::Error::other)?;
        // 类别、版本和任务号共同固定业务代次，
        // 稳定键不携带上游下载链接。
        let claim = Claim {
            owner: Owner { source: Source::Proton, task: Some(self.job.id), label: self.job.kind.label().into() },
            key: format!("{}/{}/{}/{role}/{}", self.job.kind.directory(), self.job.id, self.job.release_id, relative.display()),
            usage,
            reason: reason(usage),
        };
        out.observe(claim, path, file)
    }
}

fn preserve_log(usage: Usage) -> Usage {
    if usage == Usage::RecoveryRequired { usage } else { Usage::InUse }
}

fn reason(usage: Usage) -> Reason {
    match usage {
        Usage::Released(_) => Reason::known("cache.reason.componentSettled", "组件任务已结算，已验证残留可回收"),
        Usage::Unknown => Reason::known("cache.reason.componentEntryUnproven", "组件临时文件缺少独立或相符的归属凭据"),
        Usage::RecoveryRequired => Reason::known("cache.reason.componentRecoveryRequired", "组件或传输发布尚需对账"),
        Usage::InUse => Reason::known("cache.reason.componentEntryInUse", "安装或持久回收凭据仍引用该对象"),
    }
}

#[cfg(test)]
mod tests;
