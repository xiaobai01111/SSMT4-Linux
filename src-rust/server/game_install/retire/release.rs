//! 删除只经过任务根内已登记的私有隔离目录。持久叶名在改名前已确定，断电可直接对账。

use super::{candidate, capture::STAGE, invalid};
use crate::server::{
    download::object_identity,
    filesystem::{FileMark, leaf_mark, remove_held_dir, valid_token},
    task_cache,
};
use rusqlite::{Connection, params};
use rustix::fs::{AtFlags, RenameFlags, renameat_with, unlinkat};
use std::{fs::File, io};

// 批次不跨数百条日志长时间持有写锁；同一成员在批内只开、同步一次源目录。
const BATCH: usize = 256;
struct Leaf {
    member: i64,
    parent: [u8; 16],
    name: String,
    stamp: FileMark,
}

pub(super) fn drain(db: &Connection, id: i64, task: &File) -> io::Result<()> {
    let sql = "SELECT stage_name,stage_id FROM game_retirements WHERE job_id=?1 AND done=0";
    let (name, expected): (String, [u8; 16]) = db.query_row(sql, [id], |r| r.try_into()).map_err(io::Error::other)?;
    if !name.strip_prefix(STAGE).is_some_and(valid_token) {
        return Err(invalid());
    }
    // 每一批重新固定同一个隔离目录。若已从原名移走，绝不向另一个目录继续交接。
    loop {
        let stage = open_stage(task, &name, expected)?;
        let entries = batch(db, id)?;
        let Some(end) = entries.last() else {
            finish_stage(task, &name, stage)?;
            break;
        };
        apply(task, &stage.ok_or_else(invalid)?, &entries)?;
        acknowledge(db, id, end)?;
    }
    // 任务终态晚于隔离目录的同步和清单确认，避免漏掉一批未提交的删除。
    let sql = "UPDATE game_retirements SET done=1,stage_name=NULL,stage_id=NULL WHERE job_id=?1";
    let completed = db.execute(sql, [id]);
    completed.map(drop).map_err(io::Error::other)
}

// 掉电可能令上次最后的 rmdir 落盘而终态头尚未提交。仅在清单已空时接受缺目录。
fn open_stage(task: &File, name: &str, expected: [u8; 16]) -> io::Result<Option<File>> {
    match task_cache::local_child(task, name.as_ref()) {
        Ok(file) if object_identity(&file)? == expected => Ok(Some(file)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Ok(_) => Err(invalid()),
        Err(e) => Err(e),
    }
}

fn finish_stage(task: &File, name: &str, stage: Option<File>) -> io::Result<()> {
    if let Some(stage) = stage {
        // 用户在隔离目录放入未知项时只保留它，不递归清空任何目录。
        match remove_held_dir(task, name, &stage) {
            Err(e) if e.raw_os_error() == Some(libc::ENOTEMPTY) => (),
            result => result?,
        }
    }
    // 崩溃可能发生在 rmdir 之后、写入完成头之前，目录不存在时也须补同步。
    task.sync_all()
}

// 二级主键已按槽号和叶名排序，分批读取不在内存常驻整棵游戏的过程文件列表。
fn batch(db: &Connection, id: i64) -> io::Result<Vec<Leaf>> {
    let sql = "SELECT member,parent,name,stamp FROM game_retirement_files
        WHERE job_id=?1 ORDER BY member,name LIMIT ?2";
    let mut query = db.prepare(sql).map_err(io::Error::other)?;
    let mut rows = query.query(params![id, BATCH as i64]).map_err(io::Error::other)?;
    let mut leaves = Vec::new();
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let (member, parent, name, stamp): (_, _, String, String) = row.try_into().map_err(io::Error::other)?;
        let stamp: FileMark = serde_json::from_str(&stamp)?;
        if !allowed(member, &name) || stamp.directory || !stamp.ordinary_leaf() {
            return Err(invalid());
        }
        leaves.push(Leaf { member, parent, name, stamp });
    }
    Ok(leaves)
}

// 清单不能写路径；任务槽不包含 installer.lock，成员槽不包含任何暂存和发布的正文。
fn allowed(member: i64, name: &str) -> bool {
    match member {
        -1 => {
            matches!(
                name,
                "plan.json"
                    | crate::server::game_install::service::PROGRESS_FILE
                    | "deploy.json"
                    | "installer-attempt.json"
                    | "installer-exit.json"
                    | "installer-started"
                    | "installer-media.json"
            ) || name.strip_prefix(".game-receipt-").is_some_and(valid_token)
        }
        0.. => crate::server::download::CacheTransfer::journal_name(name),
        _ => false,
    }
}

fn source(task: &File, entry: &Leaf) -> io::Result<Option<File>> {
    let dir = if entry.member == -1 {
        task.try_clone()?
    } else {
        let open = || {
            let group = task_cache::local_child(task, "transfers".as_ref())?;
            task_cache::local_child(&group, entry.member.to_string().as_ref())
        };
        let Some(dir) = candidate(open())? else { return Ok(None) };
        dir
    };
    Ok((object_identity(&dir)? == entry.parent).then_some(dir))
}

fn apply(task: &File, stage: &File, entries: &[Leaf]) -> io::Result<()> {
    for group in entries.chunk_by(|a, b| (a.member, a.parent) == (b.member, b.parent)) {
        let parent = source(task, &group[0])?;
        for entry in group {
            // 规范槽号和名称组合在一份清单内唯一，VACUUM 不会改变重放位置。
            let slot = format!("{}-{}", entry.member, entry.name);
            entry.release(parent.as_ref(), stage, &slot)?;
        }
        if let Some(parent) = parent {
            parent.sync_all()?;
        }
    }
    stage.sync_all()
}

// 快照中的名称不能直接传给 unlink；已移入隔离的对象与原名是两个独立状态。
impl Leaf {
    fn mark(&self, parent: &File, name: &str) -> io::Result<Option<FileMark>> {
        // Linux 挂载号只在本次开机有效。各级 openat2 已拒绝跨挂载，依然核对设备和 inode。
        let mut mark = leaf_mark(parent, name.as_ref())?;
        if let Some(current) = &mut mark {
            current.identity.2 = self.stamp.identity.2;
        }
        Ok(mark)
    }

    fn release(&self, parent: Option<&File>, stage: &File, slot: &str) -> io::Result<()> {
        if let Some(moved) = self.mark(stage, slot)? {
            // 前次已改名：原名可能被新的文件占用，绝不碰它。身份矛盾则保留隔离物。
            return self.discard(stage, slot, &moved);
        }
        let Some(parent) = parent else { return Ok(()) };
        self.take(parent, stage, slot)
    }

    // 若待取原名消失或不再属于本次快照，完成该条但不碰替代物。
    fn take(&self, parent: &File, stage: &File, slot: &str) -> io::Result<()> {
        let name = self.name.as_str();
        let current = candidate(self.mark(parent, name))?.flatten();
        if current.as_ref() != Some(&self.stamp) {
            return Ok(());
        }
        match renameat_with(parent, name, stage, slot, RenameFlags::NOREPLACE) {
            Err(rustix::io::Errno::NOENT) => return Ok(()),
            result => result?,
        }
        let moved = self.mark(stage, slot)?.ok_or_else(invalid)?;
        if !self.stamp.after_rename(&moved) {
            // 名称在核对和改名之间换绑：只无覆盖还原，不把新文件当作旧对象丢弃。
            renameat_with(stage, slot, parent, name, RenameFlags::NOREPLACE)?;
            return Ok(());
        }
        self.discard(stage, slot, &moved)
    }

    fn discard(&self, stage: &File, slot: &str, moved: &FileMark) -> io::Result<()> {
        if !self.stamp.after_rename(moved) || self.mark(stage, slot)?.as_ref() != Some(moved) {
            return Err(invalid());
        }
        Ok(unlinkat(stage, slot, AtFlags::empty())?)
    }
}

// 快照已封口，唯一写者只移除按主键排序且已同步的前缀。一次 SQL 即整批提交。
fn acknowledge(db: &Connection, id: i64, end: &Leaf) -> io::Result<()> {
    let sql = "DELETE FROM game_retirement_files WHERE job_id=?1 AND (member,name)<=(?2,?3)";
    let removed = db.execute(sql, params![id, end.member, end.name]);
    removed.map(drop).map_err(io::Error::other)
}
