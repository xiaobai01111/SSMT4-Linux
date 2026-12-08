//! 每个任务的私有目录包含请求、所有权、重试和逐块回执；transfer.json 最后提交。

mod cache_scan;
mod ledger;
mod metadata;
mod publication;
mod ranges;
mod reconcile;
mod request;
mod retry;
mod state;
mod version_jobs;

use super::storage::{Identity, Stage, Target, identity};
use super::{DownloadSpec, MemberPlan, Phase, TaskId};
use crate::server::{filesystem::storage_volume, game_install::task_record, task_cache as cache};
use metadata::{Record, StoredStage};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

pub(super) use publication::{PreparedPublication, Publication};
pub(super) use ranges::{Block, RangeLayout, RangeResume, ResumeFile};
pub(super) use reconcile::Recovered;
pub(super) use retry::{RetryState, SourceCooldown, SourceFailure, Unit as RetryUnit, UnitRetry};
pub(super) use state::{Change, Intent};

pub(crate) use cache_scan::{CacheTransfer, cache_game_members, cache_release, cache_scan};
pub(crate) use index::canonical_index as cache_transfer_index;
pub(crate) use version_jobs::{discard_finished, transfer_binding};

/// 离线迁移持有服务锁；外部目标仍在原卷上，不因移动日志而失效。
pub(crate) fn check_moving_targets(root: &Path, db: Option<&rusqlite::Connection>, moving: impl Fn(&Path) -> bool) -> io::Result<()> {
    // 尚未创建任务缓存时没有占用；其他枚举错误不能视为可迁移。
    let ids = match cache::entries(root) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        other => other?,
    };
    for id in ids {
        let (dir, directory) = cache::open_task(root, id)?;
        // 移动任务目录要检查安装作业；
        // 移动目标则按下载记录独立判断。
        if moving(&dir) {
            version_jobs::check_move(&dir, id)?;
            task_record::check_move(db, id, &directory)?;
        }
        if let Some(record) = Record::load_committed(&dir, TaskId(id))?
            && record.phase.holds_destination()
            && moving(&record.path)
        {
            let path = record.path.display().to_string();
            return Err(io::Error::other(
                crate::UiIssue::new("STORAGE_UNFINISHED_DOWNLOAD", format!("迁移目录中有未完成的下载，请先完成或取消该任务：{path}"))
                    .param("path", path),
            ));
        }
    }
    Ok(())
}

mod game_members;
mod index;
mod migoto_retirement;
use crate::server::game_install::transfer::{Frozen, Stamp};
use game_members::Kind;
use index::{Index, Slot};

fn lookup(root: &Path, task: TaskId) -> io::Result<Option<Record>> {
    // 目录可能已被清理。损坏和权限错误必须向上报告，不能当作空任务。
    match cache::task_dir(root, task.0).and_then(|dir| Record::load_committed(&dir, task)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other,
    }
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

fn occupied() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "下载目标或任务号已被占用")
}

const TRANSFER_SHARDS: usize = 32;

// 清理排程与写者必须使用同一个分片函数，不按任务号猜测锁是否独立。
pub(crate) fn cache_transfer_shard(id: i64) -> usize {
    (id as usize) % TRANSFER_SHARDS
}

struct Journal {
    root: PathBuf,
    // 生产使用活动配置；脱离用户布局的独立测试队列可没有共享库。
    game_database: Option<File>,
    // 服务已持有跨进程独占租约。
    // 登记串行判重，分片锁避免无关任务互等磁盘同步。
    reservations: Mutex<()>,
    index: Mutex<Index>,
    tasks: [Mutex<()>; TRANSFER_SHARDS],
}

fn lock(mutex: &Mutex<()>) -> io::Result<MutexGuard<'_, ()>> {
    mutex.lock().map_err(|_| io::Error::other(crate::UiIssue::new("cache.reason.downloadLockInvalid", "下载日志锁已失效")))
}

fn checked_record(dir: &Path, key: Generation) -> io::Result<Record> {
    Record::load_committed(dir, key.task)?.filter(|r| r.key == key).ok_or_else(|| invalid("下载任务缺失或回执属于陈旧代"))
}

impl Record {
    fn stage_matches(&self, file: &std::fs::File) -> io::Result<bool> {
        match &self.stage {
            Some(stage) => storage_volume::matches(file, stage.data),
            None => Ok(false),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize, serde::Deserialize)]
pub(super) struct Generation {
    // ID 标识同一任务，内容代号决定哪份文件可以接续。
    pub(super) task: TaskId,
    pub(super) number: i64,
}

impl Generation {
    /// 分配任务后尚未触及暂存文件。每次登记新文件都会递增。
    pub(super) fn initial(task: TaskId) -> Self {
        Self { task, number: 0 }
    }
}

#[derive(Clone)]
pub(super) struct TransferJournal {
    journal: Arc<Journal>,
}

impl TransferJournal {
    #[cfg(test)]
    pub(super) fn new(root: PathBuf) -> Self {
        Self::with_database(root, None)
    }

    pub(super) fn with_database(root: PathBuf, game_database: Option<File>) -> Self {
        Self {
            journal: Arc::new(Journal {
                root,
                game_database,
                reservations: Mutex::new(()),
                index: Mutex::default(),
                tasks: Default::default(),
            }),
        }
    }

    pub(super) fn shutdown(self) -> io::Result<()> {
        // 即使登记锁空闲，仍持有日志的工作者也可能再次提交。
        Arc::try_unwrap(self.journal).map(|_| ()).map_err(|_| io::Error::other("下载日志仍被工作者引用"))
    }

    fn dir(&self, task: TaskId) -> io::Result<PathBuf> {
        match self.slot(task) {
            Some(slot) => slot.directory(&self.journal.root, false),
            None => cache::task_dir(&self.journal.root, task.0),
        }
    }

    fn slot_entry(&self, id: TaskId) -> Option<(Slot, Kind)> {
        let index = super::task::locked(&self.journal.index);
        // 路径索引只给出逻辑槽，后续仍逐级重新打开同卷的私有目录。
        let entry = index.slots.get(&id);
        entry.copied()
    }

    fn slot(&self, id: TaskId) -> Option<Slot> {
        self.slot_entry(id).map(|(slot, _)| slot)
    }

    // 日志索引使用既有成员归属；独立传输直接关联自身。
    pub(super) fn parent_id(&self, id: TaskId) -> i64 {
        self.slot(id).map_or(id.0, |slot| slot.parent)
    }

    pub(super) fn is_member(&self, id: TaskId) -> bool {
        self.slot(id).is_some()
    }

    pub(super) fn member_is_migoto(&self, id: TaskId) -> Option<bool> {
        self.slot_entry(id).map(|(_, kind)| kind.migoto)
    }

    fn task_lock(&self, task: TaskId) -> io::Result<MutexGuard<'_, ()>> {
        lock(self.task_gate(task))
    }

    // 清理和回执写入都必须选择实际的调度日志分片。
    fn task_gate(&self, task: TaskId) -> &Mutex<()> {
        &self.journal.tasks[cache_transfer_shard(task.0)]
    }

    fn with_record<T>(&self, key: Generation, f: impl FnOnce(&Path, &Record) -> io::Result<T>) -> io::Result<T> {
        // 在任务锁内核对代号并消费记录，避免检查后被另一代替换。
        let _guard = self.task_lock(key.task)?;
        let dir = self.dir(key.task)?;
        f(&dir, &checked_record(&dir, key)?)
    }

    fn update<T>(&self, key: Generation, f: impl FnOnce(&mut Record) -> io::Result<T>) -> io::Result<T> {
        let guard = self.task_lock(key.task)?;
        let dir = self.dir(key.task)?;
        let mut record = checked_record(&dir, key)?;
        let held = record.phase.holds_destination();
        // 闭包失败时不写入局部修改，磁盘上的旧提交仍是恢复依据。
        let value = f(&mut record)?;
        cache::write_json(&dir, "transfer.json", &record)?;
        if held && !record.phase.holds_destination() {
            super::task::locked(&self.journal.index).release(&record);
            drop(guard);
            record.notify_cache_release();
        }
        Ok(value)
    }

    fn active_target(&self, target: &Target) -> io::Result<Option<TaskId>> {
        super::task::locked(&self.journal.index).owner(target)
    }

    /// 占用键来自固定父目录句柄。
    /// 同一个目录的不同路径别名不能各持有一个任务。
    pub(super) fn reserve(&self, target: &Target, spec: &DownloadSpec, job: Option<(i64, &str)>) -> io::Result<TaskId> {
        let _registration = lock(&self.journal.reservations)?;
        target.vacant()?;
        if self.active_target(target)?.is_some() {
            return Err(occupied());
        }
        let root = &self.journal.root;
        // 安装作业复用已经授权的任务号；
        // 普通下载只能在缓存外另领新号。
        let (task, owner) = match job {
            Some((id, kind)) => (TaskId(id), Some(version_jobs::authorize(root, (id, kind), (target, spec))?)),
            None if target.path().starts_with(root) => {
                return Err(invalid("普通下载不能写入任务缓存"));
            }
            None => (TaskId(cache::allocate_for_download(root, self.journal.game_database.as_ref())?), None),
        };
        self.commit_reservation(task, (target, spec), (owner, None))
    }

    pub(super) fn reserve_launcher(&self, task: TaskId, target: &Target, spec: &DownloadSpec) -> io::Result<TaskId> {
        let _registration = lock(&self.journal.reservations)?;
        target.vacant()?;
        if target.path().starts_with(&self.journal.root) || self.active_target(target)?.is_some() {
            return Err(occupied());
        }
        self.commit_reservation(task, (target, spec), (None, None))
    }

    fn commit_reservation(
        &self,
        task: TaskId,
        input: (&Target, &DownloadSpec),
        owners: (Option<version_jobs::Owner>, Option<game_members::Owner>),
    ) -> io::Result<TaskId> {
        let (target, spec) = input;
        let (owner, game) = owners;
        // 未出现提交点时，重启可以在相同槽补建成员；不覆盖已提交的任务。
        let dir = match &game {
            Some(owner) => owner.slot.directory(&self.journal.root, true)?,
            None => self.dir(task)?,
        };
        if Record::load_committed(&dir, task)?.is_some() {
            return Err(occupied());
        }
        let record = Record {
            key: Generation::initial(task),
            path: target.path().to_owned(),
            location: target.location()?,
            job: owner,
            game,
            phase: Phase::Queued,
            intent: Intent::Run,
            stage: None,
            retired: None,
            publication: None,
            eof: None,
            error: None,
        };
        // 先保存不可变的规范请求；未出现 transfer.json 的目录永远不会被派工。
        request::save(&dir, task, spec)?;
        // 重试状态也属于派工前置数据，不能在提交点之后初始化。
        retry::initialize(&dir, record.key, spec.sources.len())?;
        cache::write_json(&dir, "transfer.json", &record)?;
        // 内存索引只能从已落盘的提交点接管；崩溃前无提交点的目录不可派工。
        let mut index = super::task::locked(&self.journal.index);
        if let Some(owner) = &record.game {
            index.slots.insert(task, (owner.slot, owner.kind()));
        }
        index.hold(&record, record.location.clone())?;
        Ok(task)
    }

    /// 在同一个原子记录里切换暂存身份和代号；
    /// 旧代回执不会作用于新文件。
    pub(super) fn register_stage(&self, previous: Generation, stage: &Stage) -> io::Result<Generation> {
        let saved =
            StoredStage { name: stage.name().to_owned(), directory: stage.directory_identity()?, data: stage.registered_data_identity() };
        let dir = self.dir(previous.task)?;
        let (key, cleanup) = self.update(previous, |record| {
            record.writable()?;
            record.key.number = previous.number.checked_add(1).ok_or_else(|| invalid("暂存代号耗尽"))?;
            // 先准备新代的重试状态，再提交指向新正文的记录。
            retry::advance(&dir, previous, record.key)?;
            if record.game.is_some() {
                record.retired = record.stage.take();
            }
            record.stage = Some(saved);
            record.eof = None;
            Ok((record.key, record.retired.is_some()))
        })?;
        if cleanup {
            self.clear_retired(key)?;
        }
        Ok(key)
    }

    /// 明确终态可以释放目标。失败时仍保留已有的暂存身份与确认行。
    pub(super) fn release(&self, key: Generation, phase: Phase) -> io::Result<()> {
        if !matches!(phase, Phase::Cancelled | Phase::Failed) {
            return Err(invalid("未结束的任务不能释放目标"));
        }
        self.update(key, |record| {
            // 重复提交同一终态是幂等的，不能借此从其他封存状态改判。
            if record.phase != phase {
                record.writable()?;
                record.phase = phase;
            }
            Ok(())
        })
    }
}

/// 安装恢复和缓存整理都按下载账本的字节序检查目录与数据文件，不混用安装登记的编码。
pub(crate) fn object_identity(file: &std::fs::File) -> io::Result<[u8; 16]> {
    Ok(pack_identity(identity(file)?))
}

fn pack_identity((device, inode): Identity) -> [u8; 16] {
    // 固定宽度编码保留 dev_t 和 ino_t 的全范围。
    let mut bytes = [0; 16];
    bytes[..8].copy_from_slice(&device.to_le_bytes());
    bytes[8..].copy_from_slice(&inode.to_le_bytes());
    bytes
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod crash_tests;

#[cfg(test)]
mod reconcile_tests;

#[cfg(test)]
mod edge_tests;

#[cfg(test)]
mod ownership_tests;

#[cfg(test)]
mod game_record_tests;

#[cfg(test)]
mod migoto_retirement_tests;
