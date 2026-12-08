//! 安装任务与传输共用十进制目录和任务号。
//! 只有已冻结、已选定的归档允许绑定。

use super::{DownloadSpec, Intent, Phase, Record, Target, TaskId, cache, invalid, ledger, lookup, pack_identity};
use crate::server::filesystem::{open_existing, storage_volume};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

/// 只记录稳定的发布身份；组件展示名、网络重定向和暂停阶段都不是所有权凭据。
#[derive(Deserialize, Serialize, PartialEq)]
pub(super) struct Owner {
    kind: String,
    release_id: String,
    checksum: String,
}

// 读取业务文件时只投影冻结的下载约束，不依赖目录下的远程缓存快照。
#[derive(Deserialize)]
struct Release {
    id: String,
    size: u64,
    checksum: String,
    url: String,
}

#[derive(Deserialize)]
struct Job {
    id: i64,
    phase: String,
    kind: String,
    release_id: String,
    release: Release,
    work_name: String,
}

impl Job {
    // 数字目录可保留其他任务遗留的文件，不因名称合法就承认其中的业务记录。
    fn load(dir: &Path, id: i64) -> io::Result<Self> {
        Self::load_at(&open_existing(dir)?, id)
    }

    fn load_at(dir: &File, id: i64) -> io::Result<Self> {
        let job: Self = cache::load(dir, "job.json".as_ref())?.ok_or_else(|| invalid("归档缺少安装所有者"))?;
        if !job.matches_directory(id) || !job.matches_release() {
            return Err(invalid("安装日志与冻结的版本或任务目录不符"));
        }
        Ok(job)
    }

    fn matches_directory(&self, id: i64) -> bool {
        self.id == id && self.work_name == id.to_string()
    }

    fn matches_release(&self) -> bool {
        matches!(self.kind.as_str(), "proton" | "dxvk" | "vkd3d") && !self.release_id.is_empty() && self.release.id == self.release_id
    }

    // 仅允许冻结的唯一来源；同一 URL 在另一任务中不代表同一归档。
    fn owner(self, spec: &DownloadSpec) -> io::Result<Owner> {
        let release = self.release;
        let url = super::super::source_url(&release.url)?;
        if spec.sources.as_slice() != [url]
            || spec.expected_length != Some(release.size)
            || spec.chunks.is_some()
            || spec.md5.is_some()
            || !digest_matches(&release.checksum, spec.sha256.as_ref())
        {
            return Err(invalid("归档请求与冻结的来源、长度或摘要不同"));
        }
        Ok(Owner { kind: self.kind, release_id: self.release_id, checksum: release.checksum })
    }
}

// 盘点保留发布和停止之间的边界；验证任务所有者时不产生网络意图或重放调度。
pub(super) fn check_cache((path, task): (&Path, &File), (record, spec): (&Record, &DownloadSpec)) -> io::Result<()> {
    if record.path != path.join("archive") || !storage_volume::matches(task, record.location.0)? || record.game.is_some() {
        return Err(invalid("组件归档目标与原任务目录不符"));
    }
    let owner = Job::load_at(task, record.key.task.0)?.owner(spec)?;
    if record.job.as_ref() != Some(&owner) {
        return Err(invalid("归档所有者与冻结组件不同"));
    }
    Ok(())
}

// SHA-512 由安装器验证：此时传输请求不得自称带有另一套 SHA-256。
fn digest_matches(checksum: &str, digest: Option<&[u8; 32]>) -> bool {
    let hexadecimal = checksum.bytes().all(|b| b.is_ascii_hexdigit());
    match (checksum.len(), digest) {
        (128, None) => hexadecimal,
        (64, Some(bytes)) if hexadecimal => {
            bytes.iter().enumerate().all(|(i, byte)| u8::from_str_radix(&checksum[2 * i..2 * i + 2], 16) == Ok(*byte))
        }
        _ => false,
    }
}

/// 首次绑定必须同时满足调用方持有的父目录、当前任务目录和冻结的业务意图。
pub(super) fn authorize(root: &Path, owner: (i64, &str), request: (&Target, &DownloadSpec)) -> io::Result<Owner> {
    let (id, kind) = owner;
    let (target, spec) = request;
    let dir = cache::task_dir(root, id)?;
    if target.path() != dir.join("archive")
        || spec.target != target.path()
        || target.location()?.0 != super::identity(&open_existing(&dir)?)?
    {
        return Err(invalid("归档目标不属于当前任务目录"));
    }
    let job = Job::load(&dir, id)?;
    if job.phase != "downloading" || job.kind != kind {
        return Err(invalid("安装任务未允许此组件开始传输"));
    }
    job.owner(spec)
}

/// 业务控制可能先于传输回执落盘，先核实同一所有者，再把未结意图带回调度器。
pub(super) fn intent(dir: &Path, record: &Record, spec: &DownloadSpec) -> io::Result<Intent> {
    let Some(expected) = &record.job else {
        return Ok(record.intent);
    };
    if record.path != dir.join("archive") {
        return Err(invalid("归档路径不在已登记的任务目录内"));
    }
    let job = Job::load(dir, record.key.task.0)?;
    let intent = aligned_intent(&job.phase, record)?;
    if &job.owner(spec)? != expected {
        return Err(invalid("归档所有者与首次绑定的冻结版本不同"));
    }
    Ok(intent)
}

fn aligned_intent(phase: &str, record: &Record) -> io::Result<Intent> {
    // 发布屏障之后，可能已经发生改名；
    // 较迟的暂停或取消不能回滚这一步。
    if record.phase == Phase::Publishing {
        return Ok(record.intent);
    }
    match phase {
        "cancelled" | "cancelling" | "failed" => Ok(Intent::Cancel),
        "paused" | "pausing" | "queued" if record.intent != Intent::Cancel => Ok(Intent::Pause),
        "paused" | "pausing" | "queued" | "downloading" => Ok(record.intent),
        _ => Err(invalid("安装阶段与活动传输不一致")),
    }
}

type Binding = (PathBuf, [u8; 16], Option<[u8; 16]>);

/// 业务日志的读取不持有下载锁；
/// 一次原子读取即可得到同代的两份磁盘身份。
pub(crate) fn transfer_binding(root: &Path, id: i64) -> io::Result<Option<Binding>> {
    let Some(record) = lookup(root, TaskId(id))? else {
        return Ok(None);
    };
    if record.job.is_none() {
        return Ok(None);
    }
    // 暂存的 inode 在 Publishing 也可能已经可见，
    // 但业务方只能使用完成回执。
    let archive = record.stage.filter(|_| record.phase == Phase::Completed).map(|s| pack_identity(s.data));
    Ok(Some((record.path, pack_identity(record.location.0), archive)))
}

/// 只清理确定结束的业务传输。
/// 最后移除提交点，清理中断可按同一凭据重放。
pub(crate) fn discard_finished(root: &Path, id: i64) -> io::Result<bool> {
    let Some(record) = lookup(root, TaskId(id))? else {
        return Ok(true);
    };
    let dir = cache::task_dir(root, id)?;
    if !may_discard(&dir, &record)? {
        return Ok(false);
    }
    // 上次清理可能已移除原请求；若还存在，必须再次证明它属于该发布。
    if let Some(spec) = super::request::load_optional(&dir, record.key.task, record.path.clone())? {
        let owner = Job::load(&dir, id)?.owner(&spec)?;
        if record.job.as_ref() != Some(&owner) {
            return Ok(false);
        }
    }
    if let Some(stage) = &record.stage {
        let target = super::reconcile::anchor(&record)?;
        super::Stage::discard(&target, &stage.name, (stage.directory, stage.data))?;
    }
    // 分块回执的所有权来自各代布局，所以它们必须在移除提交点前处理。
    ledger::discard(&dir, record.key)?;
    cache::remove_file(&dir, "request.json")?;
    cache::remove_file(&dir, "transfer.json")?;
    Ok(true)
}

fn may_discard(dir: &Path, record: &Record) -> io::Result<bool> {
    if record.job.is_none() || record.phase.holds_destination() || record.path != dir.join("archive") {
        return Ok(false);
    }
    storage_volume::matches(&open_existing(dir)?, record.location.0)
}

/// 未绑定传输的安装也可能持有缓存卷上的归档或已校验载荷，不能搬走其目录。
pub(super) fn check_move(dir: &Path, id: i64) -> io::Result<()> {
    // 尚未选定归档时 job.json 也有效，迁移检查不能要求此时已有冻结版本。
    #[derive(Deserialize)]
    struct State {
        id: i64,
        phase: String,
    }
    if let Some(state) = cache::read_json::<State>(dir, "job.json")? {
        if state.id != id {
            return Err(invalid("安装任务号与缓存目录不符"));
        }
        if !matches!(state.phase.as_str(), "cancelled" | "failed") {
            return Err(io::Error::other(format!("迁移目录中有未完成的安装任务：{id}")));
        }
    }
    Ok(())
}
