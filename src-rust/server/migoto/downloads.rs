//! 一个资源包任务持有 ZIP 与可选签名清单；进度和断点分别由下载中心与传输器管理。

use super::{
    invalid,
    packages::{self, PackagePlan, PackageSource, valid_tag},
};
use crate::server::{
    download::{DownloadSpec, MemberPlan, TaskId, object_identity},
    filesystem::{open_existing, remove_held_dir, storage_volume},
    game_install::{manifest::valid_id, transfer::Disposition},
    task_cache as cache, task_id,
};
use rusqlite::{Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 正式包与任务缓存分开；固定叶名从不取自 GitHub 附件的下载地址。
const RECORD: &str = "migoto.json";
const ASSETS: &str = "migoto-assets";
const LEAVES: [&str; 2] = ["archive.zip", "Manifest.json"];

// 摘要同时绑定附件元数据和编号闭区间的起点，不绑定随后可变的控制意图。
#[derive(Deserialize, Serialize)]
struct Plan {
    package: PackagePlan,
    first: i64,
    digest: String,
}

// 目录描述符身份使复用数字目录或移动旧日志不能冒领另一笔任务。
#[derive(Deserialize, Serialize)]
struct Record {
    id: i64,
    directory: [u8; 16],
    source: String,
    version: String,
    phase: String,
    error: Option<String>,
    plan: Option<Plan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<PackageSource>,
}

/// 持有父目录身份；没有冻结附件的排队记录不能授权底层传输。
pub(crate) struct Frozen {
    root: PathBuf,
    dir: File,
    record: Record,
}

// 疑似篡改或丢失的归属不能按缓存未命中重新下载。
fn damaged() -> io::Error {
    invalid("3DMigoto 下载任务的标识、阶段或附件计划不符。")
}

fn digest(package: &PackagePlan, first: i64) -> io::Result<String> {
    let bytes = serde_json::to_vec(&(package, first))?;
    let mut hex = String::with_capacity(64);
    const DIGITS: &[u8] = b"0123456789abcdef";
    for &byte in Sha256::digest(&bytes).iter() {
        hex.push(char::from(DIGITS[(byte >> 4) as usize]));
        hex.push(char::from(DIGITS[(byte & 15) as usize]));
    }
    Ok(hex)
}

impl Record {
    // 共用编号分配也会扫描旧资源包任务，只用原卷见证核对冻结目录。
    fn check(&self, id: i64, dir: &File) -> io::Result<()> {
        if self.id != id || !storage_volume::matches_packed(dir, self.directory)? || !valid_id(&self.source) || !valid_tag(&self.version) {
            return Err(damaged());
        }
        self.check_plan()
    }

    // 只有开始校验或解包时必须持有计划；排队与早期取消可在解析来源前发生。
    fn check_plan(&self) -> io::Result<()> {
        match self.phase.as_str() {
            "queued" | "downloading" | "pausing" | "paused" | "cancelling" => (),
            "verifying" | "extracting" if self.plan.is_some() => (),
            _ => return Err(damaged()),
        }
        if let Some(plan) = &self.plan {
            plan.package.validate(&self.source, &self.version)?;
            if plan.first <= self.id || plan.digest != digest(&plan.package, plan.first)? {
                return Err(damaged());
            }
            // 包含末项，以便拒绝可表示首号却会溢出的连续编号。
            cache::range_end(plan.first, plan.package.members(), true)?;
        }
        Ok(())
    }
}

// 高水位丢失时要保留整段子编号，包括尚未创建日志的伴随附件。
pub(crate) fn high_water(id: i64, dir: &File) -> io::Result<i64> {
    let record: Option<Record> = cache::load(dir, RECORD.as_ref())?;
    let Some(record) = record else { return Ok(id) };
    record.check(id, dir)?;
    match record.plan {
        None => Ok(id),
        Some(plan) => cache::range_end(plan.first, plan.package.members(), true),
    }
}

impl Frozen {
    // 无父日志的缓存可能属于其他下载；只有损坏的专用日志才返回错误。
    pub(crate) fn find(root: &Path, id: i64) -> io::Result<Option<Self>> {
        let dir = match cache::open_task(root, id) {
            Ok((_, dir)) => dir,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let record: Option<Record> = cache::load(&dir, RECORD.as_ref())?;
        let Some(record) = record else { return Ok(None) };
        record.check(id, &dir)?;
        Ok(Some(Self { root: root.to_owned(), dir, record }))
    }

    // 调度器只接收已冻结的附件凭据，不允许它自行解析来源或分配编号。
    pub(crate) fn load(root: &Path, id: i64) -> io::Result<Self> {
        Self::find(root, id)?.filter(|job| job.package().is_some()).ok_or_else(damaged)
    }

    // 恢复索引先核对数据库，再尝试打开任务目录；不会解析无关父任务的附件。
    pub(crate) fn committed_parent(root: &Path, id: i64, db: &Connection) -> io::Result<bool> {
        let Some(release) = completed_release(db, id)? else { return Ok(false) };
        let job = Self::find(root, id)?.ok_or_else(damaged)?;
        job.check_release(&release)
    }

    // 正常派工也使用永久回执判定终态，不能凭缓存里的旧阶段重新入队。
    pub(crate) fn matches_history(&self, db: &Connection) -> io::Result<bool> {
        match completed_release(db, self.id())? {
            Some(release) => self.check_release(&release),
            None => Ok(false),
        }
    }

    // 冒号不在来源和版本字符集内，两部分可无歧义逆向比对。
    fn check_release(&self, release: &str) -> io::Result<bool> {
        if release.split_once(':') != Some(self.key()) {
            return Err(damaged());
        }
        Ok(true)
    }

    // 先记录排队意图再向页面返回任务号；附件尚未解析时也能取消。
    pub(crate) fn new_queued(root: &Path, id: i64, (source, version): (PackageSource, &str)) -> io::Result<Self> {
        let (_, dir) = cache::open_task(root, id)?;
        let record = Record {
            id,
            directory: object_identity(&dir)?,
            source: source.id.clone(),
            version: version.to_owned(),
            phase: "queued".into(),
            error: None,
            plan: None,
            selection: Some(source),
        };
        let job = Self { root: root.to_owned(), dir, record };
        job.save()?;
        Ok(job)
    }

    // 写回只改最初固定的父目录，不跟随被替换的路径。
    fn save(&self) -> io::Result<()> {
        let (_, current) = cache::open_task(&self.root, self.record.id)?;
        if !storage_volume::matches_packed(&current, self.record.directory)? {
            return Err(damaged());
        }
        cache::save(&self.dir, RECORD.as_ref(), &self.record)
    }

    pub(crate) fn retire(&self) -> io::Result<()> {
        // 清理器先处理已证明的正文与子日志。此处只解绑父任务自己的提交点。
        let (_, current) = cache::open_task(&self.root, self.id())?;
        if !storage_volume::matches_packed(&current, self.record.directory)? {
            return Err(damaged());
        }
        // 遇到无法确权的子日志时保留父凭据，重启后也不把这些文件当作活动任务。
        match cache::local_child(&self.dir, "transfers".as_ref()) {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        remove_empty(&self.dir, ASSETS.as_ref())?;
        cache::remove_at(&self.dir, RECORD)?;
        remove_pinned_empty(&open_existing(&self.root)?, self.id().to_string().as_ref(), &current)
    }

    // 新任务不再重读活动清单；只有升级前未冻结的旧记录缺少来源快照。
    pub(crate) fn resolve_package(&mut self, data: &Path) -> io::Result<Option<PackagePlan>> {
        packages::resolve_unless_cached(data, (&self.record.source, &self.record.version), self.record.selection.take())
    }

    // 附件和区间已解析完成，必须一次写入，不暴露半份计划。
    pub(crate) fn freeze(&mut self, package: PackagePlan, first: i64) -> io::Result<()> {
        let digest = digest(&package, first)?;
        self.record.selection = None;
        self.record.plan = Some(Plan { package, first, digest });
        self.record.check_plan()?;
        self.save()
    }

    pub(crate) fn phase(&self) -> &str {
        &self.record.phase
    }
    pub(crate) fn error(&self) -> Option<&str> {
        self.record.error.as_deref()
    }
    pub(crate) fn key(&self) -> (&str, &str) {
        (&self.record.source, &self.record.version)
    }

    /// 已排队和已冻结的任务都不能为同标签、不同附件的新请求提供任务号。
    pub(crate) fn check_reuse(&self, requested: &PackageSource) -> io::Result<()> {
        let Some(expected) = &requested.pinned else { return Ok(()) };
        let existing = match self.package() {
            Some(plan) => plan.pinned_installer(),
            None => self.record.selection.as_ref().and_then(|source| source.pinned.as_ref()).map(super::sources::PinnedRelease::installer),
        };
        if existing != Some(expected.installer()) {
            return Err(invalid("已排队的 3DMigoto 任务与所请求的固定发行附件不符。"));
        }
        Ok(())
    }

    pub(crate) fn id(&self) -> i64 {
        self.record.id
    }
    pub(crate) fn package(&self) -> Option<&PackagePlan> {
        self.record.plan.as_ref().map(|p| &p.package)
    }

    // 业务锁保护阶段决定；传输恢复只看最后一次原子保存后的记录。
    pub(crate) fn transition(&mut self, phase: &str, error: Option<&str>) -> io::Result<()> {
        self.record.phase = phase.into();
        self.record.error = error.map(str::to_owned);
        self.save()
    }

    // 校验和发布沿用同一个普通文件句柄，后续不按文件名重新打开。
    pub(crate) fn open_asset(&self, index: usize) -> io::Result<File> {
        let parent = self.destination(index, false)?;
        cache::open_record(&parent, LEAVES[index].as_ref())?.ok_or_else(damaged)
    }

    // 附件顺序恒为 ZIP、可选清单；同源镜像不另占一个成员号。
    fn asset(&self, index: usize) -> io::Result<(&Plan, &str)> {
        let plan = self.record.plan.as_ref().ok_or_else(damaged)?;
        let leaf = LEAVES.get(index).filter(|_| index < plan.package.members()).ok_or_else(damaged)?;
        Ok((plan, leaf))
    }
}

impl MemberPlan for Frozen {
    fn root(&self) -> &Path {
        &self.root
    }
    fn parent(&self) -> i64 {
        self.record.id
    }
    fn is_migoto(&self) -> bool {
        true
    }
    fn digest(&self) -> &str {
        self.record.plan.as_ref().map_or("", |p| &p.digest)
    }

    // 只按计划中的编号段换算，不使用相邻顶层任务号。
    fn id_at(&self, index: usize) -> io::Result<TaskId> {
        let (plan, _) = self.asset(index)?;
        task_id::member(plan.first, index, true).map(TaskId).ok_or_else(damaged)
    }

    // 只有首次提交允许创建正文目录，恢复或确权不能顺便补建缺失目录。
    fn destination(&self, index: usize, create: bool) -> io::Result<File> {
        self.asset(index)?;
        let child = if create { cache::child } else { cache::local_child };
        child(&self.dir, ASSETS.as_ref())
    }

    // 绝对目标由受控叶名生成；冻结计划只给出预期来源和正文长度。
    fn spec(&self, index: usize) -> io::Result<DownloadSpec> {
        let (plan, leaf) = self.asset(index)?;
        let target = self.root.join(self.record.id.to_string()).join(ASSETS).join(leaf);
        plan.package.spec(index, target)
    }

    fn disposition(&self) -> io::Result<Disposition> {
        // 子传输提交与重启都重新读取落盘意图；旧句柄不能忽略后来提交的停止操作。
        let present = Self::load(&self.root, self.record.id)?;
        if present.record.directory != self.record.directory || present.digest() != self.digest() {
            return Err(damaged());
        }
        // 续传须经父工人接回；验证、解包和队列阶段都不授权新网络请求。
        match present.phase() {
            "downloading" => Ok(Disposition::Run),
            "cancelling" => Ok(Disposition::Cancel),
            _ => Ok(Disposition::Pause),
        }
    }
}

// 隐藏只影响可见历史，恢复和缓存退役仍需永久回执。
fn completed_release(db: &Connection, id: i64) -> io::Result<Option<String>> {
    db.query_row("SELECT release_id FROM install_history WHERE job_id=?1 AND kind='migoto'", [id], crate::server::database::first_column)
        .optional()
        .map_err(io::Error::other)
}

fn remove_empty(parent: &File, name: &std::ffi::OsStr) -> io::Result<()> {
    let dir = match cache::local_child(parent, name) {
        Ok(dir) => dir,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    remove_pinned_empty(parent, name, &dir)
}

// 空目录清理也必须核对原 inode，已有用户文件或替换物一律保留。
fn remove_pinned_empty(parent: &File, name: &std::ffi::OsStr, dir: &File) -> io::Result<()> {
    match remove_held_dir(parent, name, dir) {
        Ok(()) => parent.sync_all(),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ENOTEMPTY | libc::ENOENT)) => Ok(()),
        Err(error) => Err(error),
    }
}
