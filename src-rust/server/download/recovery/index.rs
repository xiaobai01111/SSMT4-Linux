//! 服务租约内的路径、目录身份和私有日志位置索引。仅启动对账需要遍历缓存。

use super::{
    Record, Target, TaskId, cache,
    game_members::{Kind, Owner},
    invalid, occupied,
};
use crate::server::{
    filesystem::{descriptor, storage_volume},
    game_install::task_record,
    migoto::downloads::Frozen as Migoto,
};
use std::{
    collections::{HashMap, HashSet},
    ffi::OsString,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

// 私有槽位只记录所属父任务与序号，不依赖子编号的数值顺序。
#[derive(Clone, Copy, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(super) struct Slot {
    pub parent: i64,
    pub member: usize,
}

impl Slot {
    pub(super) fn directory(self, root: &Path, create: bool) -> io::Result<PathBuf> {
        let (path, task) = cache::open_task(root, self.parent)?;
        // 建目录只在首次预留时允许；恢复定位不能重造已丢失的日志路径。
        let child = if create { cache::child } else { cache::local_child };
        let transfers = child(&task, "transfers".as_ref())?;
        let member = self.member.to_string();
        child(&transfers, member.as_ref())?;
        Ok(path.join("transfers").join(member))
    }
}

#[derive(Default)]
pub(super) struct Index {
    // ID 始终定位原始日志。目标占用则随 Failed、Cancelled 或 Completed 释放。
    pub slots: HashMap<TaskId, (Slot, Kind)>,
    paths: HashMap<PathBuf, (TaskId, u64)>,
    locations: HashMap<(super::Identity, OsString), TaskId>,
    // 新鲜证明只存在于这次服务租约；
    // 恢复的已完成条目必须重读正文。
    pub fresh: HashMap<TaskId, crate::server::game_install::transfer::Stamp>,
}

impl Index {
    pub(super) fn owner(&self, target: &Target) -> io::Result<Option<TaskId>> {
        // 先查原路径；命中时无需再调用 fstat 取目录身份。
        if let Some(&(id, _)) = self.paths.get(target.path()) {
            return Ok(Some(id));
        }
        let location = target.location()?;
        let owner = self.locations.get(&location);
        Ok(owner.copied())
    }
    pub(super) fn location(&self, r: &Record) -> (super::Identity, OsString) {
        let ((saved, inode), leaf) = &r.location;
        let device = self.paths.get(&r.path).filter(|(task, _)| *task == r.key.task).map_or(*saved, |&(_, device)| device);
        ((device, *inode), leaf.clone())
    }

    pub(super) fn hold(&mut self, r: &Record, location: (super::Identity, OsString)) -> io::Result<()> {
        if self.paths.contains_key(&r.path) || self.locations.contains_key(&location) {
            return Err(occupied());
        }
        self.paths.insert(r.path.clone(), (r.key.task, location.0.0));
        self.locations.insert(location, r.key.task);
        Ok(())
    }
    pub(super) fn release(&mut self, r: &Record) {
        // 迟到的终态不能解除其他任务随后取得的占用。
        let Some(&(task, device)) = self.paths.get(&r.path).filter(|(task, _)| *task == r.key.task) else {
            return;
        };
        self.paths.remove_entry(&r.path);
        let location = ((device, r.location.0.1), r.location.1.clone());
        if self.locations.get(&location) == Some(&task) {
            self.locations.remove_entry(&location);
        }
    }
    pub(super) fn scan(root: &Path, database: Option<&File>) -> io::Result<(Self, Vec<Record>)> {
        let mut scan = IndexScan { index: Self::default(), records: Vec::new(), config: database, db: None };
        let mut top = HashSet::new();
        // 未提交的子目录可由相同的父计划补交。
        // 绝不根据目录名构造下载请求。
        for id in cache::entries(root)? {
            top.insert(TaskId(id));
            scan.parent(root, id)?;
        }
        if scan.index.slots.keys().any(|id| top.contains(id)) {
            return Err(invalid("内部传输编号与顶层任务重叠"));
        }
        // 先验证全局编号，再让活动记录取得目标占用。
        for record in scan.records.iter().filter(|r| r.phase.holds_destination()) {
            scan.index.hold(record, live_location(record))?;
        }
        Ok((scan.index, scan.records))
    }

    fn insert_nested(&mut self, slot: Slot, record: &Record) -> io::Result<()> {
        let task = record.key.task;
        record.validate(task)?;
        let kind = record.game.as_ref().map_or_else(Kind::default, Owner::kind);
        if task.0 <= 0 || self.slots.insert(task, (slot, kind)).is_some() {
            return Err(occupied());
        }
        Ok(())
    }
}

fn live_location(record: &Record) -> (super::Identity, OsString) {
    let ((device, inode), leaf) = &record.location;
    let parent = record.path.parent().expect("绝对目标已核对文件名");
    ((storage_volume::live_device(parent, *device), *inode), leaf.clone())
}

struct IndexScan<'a> {
    index: Index,
    records: Vec<Record>,
    // 首次遇到可能有成员的父目录才打开共享库，整个扫描复用同一连接。
    config: Option<&'a File>,
    db: Option<crate::server::database::Database>,
}

impl IndexScan<'_> {
    fn members_retired(&mut self, (root, id): (&Path, i64), parent: &File) -> io::Result<bool> {
        if let Some(config) = self.config.take() {
            self.db = task_record::open_in(config)?;
        }
        let Some(db) = self.db.as_ref() else {
            return Ok(false);
        };
        // 先查兼容的游戏终态凭据，不让其他业务的历史改变其恢复顺序。
        let db = db.read_connection().map_err(io::Error::other)?;
        Ok(task_record::members_retired(db, id, parent)? || Migoto::committed_parent(root, id, db)?)
    }

    fn parent(&mut self, root: &Path, id: i64) -> io::Result<()> {
        let (path, parent) = cache::open_task(root, id)?;
        // 目录可已部分回收，也可含无归属的坏文件。只在长久凭据确证后停止解读成员日志。
        let dirs = cache::local_child(&parent, "transfers".as_ref());
        let missing = dirs.as_ref().is_err_and(|e| e.kind() == io::ErrorKind::NotFound);
        if !missing && self.members_retired((root, id), &parent)? {
            return Ok(());
        }
        if let Some(record) = Record::load_committed(&path, TaskId(id))? {
            self.records.push(record);
        }
        // 顶层可为版本安装、普通下载或尚未派工的游戏；
        // 不存在 transfers 并非损坏。
        if missing {
            return Ok(());
        }
        self.members(id, &dirs?)
    }

    fn members(&mut self, parent: i64, dirs: &File) -> io::Result<()> {
        // 数字名仅提供查找线索；只把存在提交点的成员放进索引。
        for entry in fs::read_dir(descriptor(dirs))? {
            let name = entry?.file_name();
            let Some(member) = canonical_index(&name) else {
                continue;
            };
            let fd = cache::local_child(dirs, &name)?;
            if let Some(record) = cache::load(&fd, "transfer.json".as_ref())? {
                self.index.insert_nested(Slot { parent, member }, &record)?;
                self.records.push(record);
            }
        }
        Ok(())
    }
}

// 01 与 1 不代表两项不同成员，否则多个目录能为同一数字提供互相矛盾的回执。
pub(crate) fn canonical_index(name: &std::ffi::OsStr) -> Option<usize> {
    let n = name.to_str()?.parse::<usize>().ok()?;
    (name == n.to_string().as_str()).then_some(n)
}
