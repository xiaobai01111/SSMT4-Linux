//! 安装介质以过程凭据逐件确权，成功后只读取终态和持久介质凭据。
//! 正式游戏和 Prefix 不在缓存范围内。

mod media_receipts;
mod release;
mod settlement;
mod transfer_slots;

use super::{
    Record,
    deploy::CacheDeployment,
    invalid,
    journal::frozen,
    layout::MEDIA,
    manifest::Plan,
    transfer::{Frozen, parent_of},
};
use crate::server::{
    cache_management::{Claim, Inventory, Observation, Owner, Reason, Source, Stamp, Usage},
    download::{self, CacheTransfer, Phase, object_identity},
    filesystem::storage_volume,
    game_install::task_record,
    task_cache,
};
use media_receipts::ReceiptSet;
pub(super) use media_receipts::snapshot;
pub(crate) use release::{GameRelease, LockedGameRelease};
use rusqlite::Connection;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

// 目录描述符固定扫描对象，绝对路径只用来组成快照路径和解释旧传输目标。
struct Game {
    path: PathBuf,
    directory: File,
    record: Record,
    receipts: Option<ReceiptSet>,
}

pub(crate) fn cache_scan(root: &Path, id: i64, out: &mut Inventory) -> io::Result<()> {
    // 单个任务出错仍保留已证明的占用小计；同组的释放资格必须同时撤回。
    let Some(game) = Game::load(root, id, out.database())? else {
        return Ok(());
    };
    let start = out.entries.len();
    let result = game.collect(root, out);
    if result.is_err() {
        protect(&mut out.entries[start..]);
    }
    // 即使计划已入库且分卷全部释放，未知文件仍须列入占用，不能把整棵任务当空目录。
    out.task_directories.push((game.path, Stamp::capture(&game.directory)?));
    result
}

impl Game {
    fn load(root: &Path, id: i64, db: Option<&Connection>) -> io::Result<Option<Self>> {
        let (path, directory) = task_cache::open_task(root, id)?;
        let Some(record) = (match db {
            Some(db) => task_record::load_from::<Record>(db, id, &directory)?,
            // 离线库不影响普通下载，也不能给已失去头记录的介质授予清理权。
            None => task_record::load_legacy(id, &directory)?,
        }) else {
            return Ok(None);
        };
        record.validate(id)?;
        let receipts = match db {
            Some(db) if record.phase == "complete" => ReceiptSet::load(db, &record)?,
            _ => None,
        };
        Ok(Some(Self { path, directory, record, receipts }))
    }

    fn collect(&self, root: &Path, out: &mut Inventory) -> io::Result<()> {
        if let Some(receipts) = &self.receipts {
            return receipts.collect(self, out);
        }
        // 旧版兼容及失败重启仍需原过程回执；成功归档任务不进入此分支。
        // 若库暂时不可读，对旧日志仍可给出占用，但不能出具释放资格。
        if let Some(file) = task_cache::open_record(&self.directory, "game.json".as_ref())? {
            self.record_file(out, "game.json", &file)?;
        }
        // 显示文件不是介质的归属证据。同名异常项留给未登记扫描，不能截断其余成员的盘点。
        if let Err(error) = self.observe_progress(out) {
            out.issues.push(format!("游戏安装任务 {} 的进度快照：{error}", self.record.id));
        }
        let Some(sha) = self.record.plan_sha256.as_deref() else {
            return Ok(());
        };
        let db = out.database().ok_or_else(|| out.database_error())?;
        let (frozen, plan) = frozen(root, (&self.directory, &self.record), db)?;
        // 持久任务头保存真实终态时刻；进行中的文件 mtime 不等于结算时间。
        let ended = if matches!(self.record.phase.as_str(), "complete" | "failed" | "cancelled") {
            task_record::updated_at(db, self.record.id, &self.directory)?
        } else {
            None
        };
        self.record_file(out, "plan.json", &plan)?;
        // 旧版部署与子传输仍须使用同一计划摘要判断物理目录归属。
        let deploy = CacheDeployment::load((root, &self.directory), (self.record.id, sha))?;
        let usage = settlement::usage((&self.record, frozen.plan()), (deploy.as_ref(), ended), out);
        let usage = self.visit_members(&frozen, (deploy.as_ref(), usage), out)?;
        self.visit_deployment(out, (deploy.as_ref(), frozen.plan()), usage)
    }

    fn observe_progress(&self, out: &mut Inventory) -> io::Result<()> {
        let sample = super::samples::read_snapshot(&self.directory, &self.record);
        if let Some((file, _, _)) = crate::server::game_install::retire::candidate(sample)?.flatten() {
            self.record_file(out, super::samples::NAME, &file)?;
        }
        Ok(())
    }

    fn visit_deployment(&self, out: &mut Inventory, (deploy, plan): (Option<&CacheDeployment>, &Plan), usage: Usage) -> io::Result<()> {
        let Some(deploy) = deploy else { return Ok(()) };
        self.record_file(out, "deploy.json", &deploy.file)?;
        let setup = self.settled_setup(deploy, plan, usage)?;
        // 档位不受兄弟文件名影响，只把已经核验的同一叶交给可选状态。
        // 正式根只用于核对绑定；树遍历不会把游戏本体或 Prefix 加入结果。
        deploy.visit_trees((&self.directory, &self.record.folder), |leaf, file| {
            self.observe(out, (self.path.join(&leaf), file), ("candidate", candidate_usage((&leaf, file), setup.as_ref(), usage)?))
        })?;
        self.visit_installer(out)
    }

    fn settled_setup(&self, deploy: &CacheDeployment, plan: &Plan, usage: Usage) -> io::Result<Option<(PathBuf, Stamp)>> {
        // 仅成功且全部成员排空的安装器可释放已验单件。
        // 其他候选仍供部署恢复使用。
        if self.record.phase != "complete" || !matches!(usage, Usage::Released(_)) {
            return Ok(None);
        }
        let proof = deploy.unpacked_setup(&self.directory, (self.record.id, self.record.sha()?, plan))?;
        proof.map(|(path, file)| Ok((path, Stamp::capture(&file)?))).transpose()
    }

    fn visit_installer(&self, out: &mut Inventory) -> io::Result<()> {
        // 这些凭据也保存失去宿主后的向导回执，
        // 并非可再下载的安装正文。
        for name in ["installer-media.json", "installer-attempt.json", "installer-started", "installer-exit.json", "installer.lock"] {
            if let Some(file) = task_cache::open_record(&self.directory, name.as_ref())? {
                self.record_file(out, name, &file)?;
            }
        }
        Ok(())
    }

    fn visit_members(&self, frozen: &Frozen, (deploy, usage): (Option<&CacheDeployment>, Usage), out: &mut Inventory) -> io::Result<Usage> {
        let start = out.entries.len();
        let media = media(&self.directory, deploy)?;
        let mut held = false;
        download::cache_game_members(frozen, (&self.path, &self.directory), |index, member| {
            held |= member.holds_target();
            self.visit_member(out, (index, &frozen.plan().assets[index].path, &member), (media.as_ref(), usage))
        })?;
        // 失败结算可能只暂停了兄弟传输，仍占用的成员保护整组介质。
        if held && matches!(usage, Usage::Released(_)) {
            protect(&mut out.entries[start..]);
            return Ok(Usage::RecoveryRequired);
        }
        Ok(usage)
    }

    fn visit_member(
        &self,
        out: &mut Inventory,
        (index, path, member): (usize, &str, &CacheTransfer),
        (media, usage): (Option<&File>, Usage),
    ) -> io::Result<()> {
        // 分卷或压缩块可能历经多代暂存，
        // 复核键必须包含成员序号和代号。
        let key = format!("member-{index}-{}", member.generation());
        member.logs(|path, file| self.observe(out, (path, file), (&key, Usage::InUse)))?;
        let Some(root) = media else { return Ok(()) };
        let parent = parent_of(root, path, false)?;
        let usage = match member.phase() {
            Phase::Publishing | Phase::RecoveryConflict => Usage::RecoveryRequired,
            _ => usage,
        };
        member.payloads(&parent, |path, file| self.observe(out, (path, file), (&key, usage)))
    }

    fn record_file(&self, out: &mut Inventory, name: &str, file: &File) -> io::Result<()> {
        // 未持久归档前，日志仍可能供恢复或旧版安装迁移使用。
        self.observe(out, (self.path.join(name), file), ("journal", Usage::InUse))
    }

    fn observe(&self, out: &mut Inventory, (path, file): (PathBuf, &File), category: (&str, Usage)) -> io::Result<()> {
        out.entries.push(self.observation((path, file), category)?);
        Ok(())
    }

    fn observation(&self, (path, file): (PathBuf, &File), (role, usage): (impl std::fmt::Display, Usage)) -> io::Result<Observation> {
        // 对外键始终来自业务凭据和原相对路径，不把目录名当作独立清理授权。
        let relative = path.strip_prefix(&self.path).map_err(|_| invalid())?;
        let sha = self.record.plan_sha256.as_deref().unwrap_or("pending");
        let claim = Claim {
            owner: Owner { source: Source::GameInstall, task: Some(self.record.id), label: self.record.folder.clone() },
            key: format!("{}/{sha}/{role}/{}", self.record.id, relative.display()),
            usage,
            reason: reason(usage),
        };
        Ok(Observation { claim, path, stamp: Stamp::capture(file)? })
    }
}

fn check_binding(directory: &File, record: &Record, id: i64) -> io::Result<()> {
    // 发布快照可由恢复器带入已有头，不能假定它刚从当前目录重新打开。
    record.validate(id)?;
    // 复制的目录不能继承清理权限。
    if !storage_volume::matches_packed(directory, record.directory)? {
        return Err(invalid());
    }
    Ok(())
}

fn media(task: &File, deploy: Option<&CacheDeployment>) -> io::Result<Option<File>> {
    // 文件直装会把原介质 inode 搬出缓存。
    // 这个分支只找同名缓存子目录，不追踪改名后的本体。
    if let Some(deploy) = deploy {
        return deploy.media(task);
    }
    match task_cache::local_child(task, MEDIA.as_ref()) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        result => result.map(Some),
    }
}

fn candidate_usage((path, file): (&Path, &File), setup: Option<&(PathBuf, Stamp)>, usage: Usage) -> io::Result<Usage> {
    // 同名替换不能继承安装器身份。
    // 整树内其他叶子没有独立凭据，即使为空间统计也不授予删除。
    if let Some((_, stamp)) = setup.filter(|(known, _)| known == path) {
        if Stamp::capture(file)? != *stamp {
            return Err(invalid());
        }
        return Ok(usage);
    }
    Ok(if matches!(usage, Usage::Released(_)) { Usage::Unknown } else { usage })
}

fn protect(entries: &mut [crate::server::cache_management::Observation]) {
    // 已经识别的空间仍报告给页面，
    // 清理资格在出现任一组级冲突后统一撤回。
    for entry in entries.iter_mut().filter(|entry| matches!(entry.claim.usage, Usage::Released(_))) {
        entry.claim.usage = Usage::RecoveryRequired;
        entry.claim.reason = reason(Usage::RecoveryRequired);
    }
}

fn reason(usage: Usage) -> Reason {
    match usage {
        Usage::Released(_) => Reason::known("cache.reason.installSettled", "安装已结算，原下载介质可回收"),
        Usage::RecoveryRequired => Reason::known("cache.reason.installRecoveryRequired", "安装介质或候选需要保留以供核对和恢复"),
        Usage::Unknown => Reason::known("cache.reason.installEntryUnproven", "已结算候选中的文件没有逐件归属凭据"),
        _ => Reason::known("cache.reason.installEntryInUse", "安装、校验或卸载仍可能使用该对象"),
    }
}

#[cfg(test)]
mod tests;
