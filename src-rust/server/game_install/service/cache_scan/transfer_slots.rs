//! 过程记录退役后，空槽才是独立缓存候选；从不递归删除槽内的内容。

use super::{Game, Usage, invalid, task_cache};
use crate::server::{
    cache_management::{Observation, Release},
    download::cache_transfer_index,
    filesystem::descriptor,
    game_install::retire,
    task_id,
};
use rusqlite::Connection;
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    path::Path,
};

const TRANSFERS: &str = "transfers";
// 复核键和介质键不能混用，但两者会争用同一个真实下载分片。
pub(super) const ROLE: &str = "transfer-slot-";

// 正式发布与过程回收各有终态；未排空或仍需恢复的任务不能回收槽位。
pub(super) fn available(game: &Game, db: &Connection, usage: Usage) -> io::Result<bool> {
    if !matches!(usage, Usage::Released(_)) {
        return Ok(false);
    }
    retire::finished(db, game.record.id)
}

pub(super) fn collect(game: &Game, (db, entries): (&Connection, &mut Vec<Observation>), usage: Usage) -> io::Result<()> {
    if !available(game, db, usage)? {
        return Ok(());
    }
    let Some(parent) = parent(game)? else {
        return Ok(());
    };
    // 只读盘点打开已有目录；缺少容器并不需要创建它。
    let path = game.path.join(TRANSFERS);
    let children = fs::read_dir(descriptor(&parent))?;
    for entry in children {
        let name = entry?.file_name();
        entries.extend(observe_slot(game, (&path, &parent, &name), usage)?);
    }
    Ok(())
}

fn observe_slot(game: &Game, (path, parent, name): (&Path, &File, &OsStr), usage: Usage) -> io::Result<Option<Observation>> {
    let Some(id) = member(game, name) else {
        return Ok(None);
    };
    let Some(slot) = directory(parent, name)? else {
        return Ok(None);
    };
    // 未知文件、非空槽、异卷目录及别名都不能借用同号成员的归属。
    if !empty(&slot)? {
        return Ok(None);
    }
    observation(game, (path.join(name), &slot), (id, usage)).map(Some)
}

pub(super) fn pin(game: &Game, (relative, usage): (&Path, Usage)) -> io::Result<Option<(Observation, File, File)>> {
    let name = relative.file_name().ok_or_else(invalid)?;
    // 只认可一层槽目录，不让请求指向容器、成员内部目录或缓存外的路径。
    if relative.parent() != Some(Path::new(TRANSFERS)) {
        return Err(invalid());
    }
    let id = member(game, name).ok_or_else(invalid)?;
    let Some(parent) = parent(game)? else {
        return Ok(None);
    };
    let Some(slot) = directory(&parent, name)? else {
        return Ok(None);
    };
    // 盘点以后写入的文件不能随同槽移走；最终仍由内核拒绝 rmdir 非空目录。
    if !empty(&slot)? {
        return Err(io::Error::other("盘点后的传输槽位已不为空"));
    }
    let fresh = observation(game, (game.path.join(relative), &slot), (id, usage))?;
    Ok(Some((fresh, parent, slot)))
}

pub(super) fn release(game: &Game, db: &Connection, request: &Release<'_>) -> io::Result<bool> {
    // 单件和容量清理也在父任务及子传输锁内使用相同的结算条件。
    let receipts = game.receipts.as_ref().ok_or_else(invalid)?;
    let usage = receipts.usage(game, db)?;
    if !available(game, db, usage)? {
        return Err(invalid());
    }
    let expected = request.expected;
    let relative = expected.path.strip_prefix(&game.path).map_err(|_| invalid())?;
    let Some((fresh, parent, slot)) = pin(game, (relative, usage))? else {
        return Ok(false);
    };
    if fresh.claim.key != expected.claim.key {
        return Err(invalid());
    }
    request.unlink(&fresh, &parent, &slot)
}

fn parent(game: &Game) -> io::Result<Option<File>> {
    directory(&game.directory, OsStr::new(TRANSFERS))
}

fn directory(parent: &File, name: &OsStr) -> io::Result<Option<File>> {
    // 限在实际父目录内重开，不穿透链接、子挂载或不属于当前用户的目录。
    retire::candidate(task_cache::local_child(parent, name))
}

fn empty(slot: &File) -> io::Result<bool> {
    // read_dir 已排除点目录；读到任何一项就停止，不读取其中的文件。
    let mut entries = fs::read_dir(descriptor(slot))?;
    Ok(entries.next().transpose()?.is_none())
}

fn member(game: &Game, name: &OsStr) -> Option<i64> {
    // 目录按计划序号命名；实际分片锁要使用同一预约区间映射出的下载号。
    let index = cache_transfer_index(name).filter(|&index| index < game.record.transfer_count)?;
    task_id::member(game.record.first_transfer?, index, game.record.snowflake_transfers)
}

fn observation(game: &Game, (path, slot): (std::path::PathBuf, &File), (id, usage): (i64, Usage)) -> io::Result<Observation> {
    let mut observed = game.observation((path, slot), (format_args!("{ROLE}{id}"), usage))?;
    // 沿用已结算用途和原保留期，只替换对用户可见的归属原因。
    observed.claim.reason = "已结算的空传输槽位".into();
    Ok(observed)
}
