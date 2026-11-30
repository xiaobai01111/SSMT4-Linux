//! 普通下载的目标盘和任务日志分别固定；
//! 盘点不用启动恢复或申请正文写权限。

mod release;
mod transfer;

use super::{Phase, Record, Stage, TaskId, cache, invalid, ledger, reconcile, request, retry};
use crate::server::cache_management::{Claim, Inventory, Owner, Reason, Source, Usage};
use std::{
    fs::File,
    io::{self, BufReader},
    path::{Path, PathBuf},
    time::SystemTime,
};

pub(crate) use release::cache_release;
pub(crate) use transfer::{CacheTransfer, cache_game_members};

struct Scan<'a> {
    path: PathBuf,
    directory: File,
    record: Record,
    released: Option<SystemTime>,
    inventory: &'a mut Inventory,
}

pub(crate) fn cache_scan(root: &Path, id: i64, out: &mut Inventory) -> io::Result<()> {
    let (path, directory) = cache::open_task(root, id)?;
    let Some(file) = cache::open_record(&directory, "transfer.json".as_ref())? else {
        return Ok(());
    };
    let record: Record = serde_json::from_reader(BufReader::new(&file))?;
    record.validate(TaskId(id))?;
    // 私有子传输和组件归档分别交给其业务来源，
    // 不在普通队列重复计量。
    if record.job.is_some() || record.game.is_some() {
        return Ok(());
    }
    if record.path.starts_with(root) || record.retired.is_some() {
        return Err(invalid("普通下载的目标或暂存归属不符"));
    }
    // 释放时间取自和刚核对的传输内容相同的 inode。
    Scan { path, directory, record, released: file.metadata()?.modified().ok(), inventory: out }.collect(&file)
}

impl Scan<'_> {
    // 仅改动本次任务追加的条目，
    // 其他任务的扫描结果不参与这次归属判断。
    fn collect(&mut self, record: &File) -> io::Result<()> {
        let start = self.inventory.entries.len();
        let result = self.collect_files(record);
        // 证据矛盾时仍报告已观察到的空间。
        // 整项等待恢复，避免单条回执绕过冲突。
        if result.is_err() {
            for entry in &mut self.inventory.entries[start..] {
                entry.claim.usage = Usage::RecoveryRequired;
                entry.claim.reason = reason(Usage::RecoveryRequired);
            }
        }
        result
    }

    fn collect_files(&mut self, record: &File) -> io::Result<()> {
        let history = if self.usage() == Usage::RecoveryRequired { Usage::RecoveryRequired } else { Usage::InUse };
        self.observe("transfer.json", record, history)?;
        let file = cache::open_record(&self.directory, "request.json".as_ref())?.ok_or_else(|| invalid("缺少已提交下载的原始请求"))?;
        let spec = request::inspect(&file, self.record.key.task, self.record.path.clone())?;
        self.observe("request.json", &file, history)?;
        // 历史页面在重启后仍从当前代快照恢复重试计数。
        let (name, file) = retry::inspect(&self.directory, self.record.key, spec.sources.len())?;
        self.observe(&name, &file, history)?;
        if self.record.stage.is_none() {
            return Ok(());
        }

        let usage = self.usage();
        let entries = &mut self.inventory;
        let key = self.record.key;
        let path = &self.path;
        ledger::inspect(&self.directory, (&self.record, &spec), |leaf, file| {
            entries.observe(claim(key, leaf, usage), path.join(leaf), file)
        })?;
        self.stage(usage)
    }

    fn stage(&mut self, usage: Usage) -> io::Result<()> {
        let Some(stored) = &self.record.stage else {
            return Ok(());
        };
        // 完成的普通下载只拥有历史。
        // 成品以及之后用户手动归还的同 inode 正文都保留。
        if self.record.phase == Phase::Completed {
            return Ok(());
        }
        let target = reconcile::anchor(&self.record)?;
        let stage = match Stage::pin(&target, &stored.name, (stored.directory, stored.data)) {
            Ok(stage) => stage,
            Err(e) if e.kind() == io::ErrorKind::NotFound && matches!(usage, Usage::Released(_) | Usage::RecoveryRequired) => {
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        // 外部目标只允许从已核对的父目录定位日志唯一记录的暂存名。
        let path = self.record.path.with_file_name(&stored.name).join("data");
        self.inventory.observe(claim(self.record.key, "data", usage), path, stage.file())
    }

    // 发布中即使缓存看似完整，也需要等待原发布事务完成。
    fn usage(&self) -> Usage {
        match self.record.phase {
            Phase::Completed => Usage::Released(self.released),
            Phase::Cancelled | Phase::Failed if self.record.publication.is_none() => Usage::Released(self.released),
            Phase::Publishing | Phase::RecoveryConflict | Phase::Cancelled | Phase::Failed => Usage::RecoveryRequired,
            _ => Usage::InUse,
        }
    }

    fn observe(&mut self, leaf: &str, file: &File, usage: Usage) -> io::Result<()> {
        self.inventory.observe(claim(self.record.key, leaf, usage), self.path.join(leaf), file)
    }
}

fn reason(usage: Usage) -> Reason {
    match usage {
        Usage::Released(_) => Reason::known("cache.reason.transferSettled", "传输已结束，该对象无需用于恢复"),
        Usage::RecoveryRequired => Reason::known("cache.reason.transferRecoveryRequired", "传输需要恢复或核对凭据"),
        _ => Reason::known("cache.reason.transferReferenced", "传输断点或永久历史仍引用该对象"),
    }
}

// 稳定键用任务代次和固定叶角色，不包含作为网络凭据的源地址。
fn claim(key: super::Generation, leaf: &str, usage: Usage) -> Claim {
    Claim {
        owner: Owner { source: Source::Download, task: Some(key.task.0), label: "下载传输".into() },
        key: format!("{}/{}/{leaf}", key.task.0, key.number),
        usage,
        reason: reason(usage),
    }
}

#[cfg(test)]
mod tests;
