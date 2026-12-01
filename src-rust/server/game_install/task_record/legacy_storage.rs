//! 旧父日志先提交进库，再用同卷隔离回收已经认领的原文件。
//! 原印记保留旧版本来源，隔离位置只在仍有回收待办时存在。

use super::{LEGACY, invalid, nanos};
use crate::server::filesystem::{FileIdentity, FileMark, Isolation, leaf_mark};
use rusqlite::{Connection, OptionalExtension, params};
use std::{fs::File, io, time::SystemTime};

type Task<'a> = (i64, &'a File);

pub(super) fn import(db: &Connection, (id, dir): Task<'_>, source: (&str, &FileMark, SystemTime)) -> io::Result<()> {
    let stage = Isolation::reserve(dir)?;
    let saved = register(db, (id, &stage), source);
    if saved.is_err() {
        // 失败事务尚未移动正文；正常返回前回收空隔离，断电时不盲认随机目录。
        stage.finish()?;
        return saved;
    }
    // 下面失败不能回退父状态；隔离身份留库供下次启动重放。
    complete(db, (id, dir), (&stage, source.1))
}

// 隔离与旧日志在任务目录同卷；登记的目录身份不同于正文文件印记。
pub(super) fn register(db: &Connection, (id, stage): (i64, &Isolation<'_>), source: (&str, &FileMark, SystemTime)) -> io::Result<()> {
    let (text, original, time) = source;
    let location = serde_json::to_string(&(stage.token(), stage.identity()?))?;
    let stamp = serde_json::to_string(original)?;
    // 父记录、原印记和隔离身份不可分批提交，否则强杀后无法定位已移走的原件。
    let sql = "INSERT INTO download_tasks(job_id,kind,record,updated_ns,legacy_mark,legacy_stage)
        VALUES(?1,'game',?2,?3,?4,?5)";
    let changed = db.execute(sql, params![id, text, nanos(time)?, stamp, location]).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(io::Error::other("未能提交旧游戏父任务"));
    }
    Ok(())
}

pub(super) fn resume(db: &Connection, (id, dir): Task<'_>) -> io::Result<()> {
    let sql = "SELECT legacy_mark,legacy_stage FROM download_tasks WHERE job_id=?1 AND kind='game' AND legacy_stage IS NOT NULL";
    let waiting: Option<(String, String)> = db.query_row(sql, [id], |row| row.try_into()).optional().map_err(io::Error::other)?;
    let Some((stamp, location)) = waiting else {
        return Ok(());
    };
    let (token, identity): (String, FileIdentity) = serde_json::from_str(&location)?;
    match Isolation::reopen(dir, &token, identity) {
        Ok(Some(stage)) => {
            let original = serde_json::from_str(&stamp)?;
            complete(db, (id, dir), (&stage, &original))
        }
        // 重启发现空隔离已移除时，只结清库内待办；不重新认领同名旧日志。
        Ok(None) => finish(db, id),
        Err(error) => {
            warn(id, &error);
            Ok(())
        }
    }
}

fn complete(db: &Connection, (id, dir): Task<'_>, (stage, original): (&Isolation<'_>, &FileMark)) -> io::Result<()> {
    match retire(dir, stage, original) {
        Ok(()) => finish(db, id),
        Err(error) => {
            warn(id, &error);
            Ok(())
        }
    }
}

fn warn(id: i64, error: &io::Error) {
    // 挂载失效或遇到可疑替代物都不阻断已经提交的父任务；保留待办供原卷恢复。
    crate::logging::business::recovery("game_install", Some(id), &error.to_string());
}

fn retire(dir: &File, stage: &Isolation<'_>, original: &FileMark) -> io::Result<()> {
    if let Some(body) = stage.body()? {
        // 改名会改变 ctime。其它属性不符代表隔离名中不是原件，不能按日志删除。
        if !original.after_rename(&body) {
            return Err(invalid());
        }
        stage.discard(&body)?;
    } else if leaf_mark(dir, LEGACY.as_ref())?.as_ref() == Some(original) {
        move_original(stage, original)?;
    }
    // 跨目录改名和解除均须同步，才能在数据库里清除最后的重放线索。
    stage.sync()?;
    stage.finish()
}

fn move_original(stage: &Isolation<'_>, original: &FileMark) -> io::Result<()> {
    stage.take(LEGACY.as_ref())?;
    let moved = stage.body()?.ok_or_else(invalid)?;
    if original.after_rename(&moved) {
        return stage.discard(&moved);
    }
    // 竞争者换入的文件不属于应用。原名被再占用时，无覆盖还原会保留隔离现场。
    stage.restore(LEGACY.as_ref())
}

fn finish(db: &Connection, id: i64) -> io::Result<()> {
    // 只清隔离位置；未来的下载恢复仍需从原印记识别旧版已完成记录。
    let sql = "UPDATE download_tasks SET legacy_stage=NULL WHERE job_id=?1 AND kind='game'";
    let changed = db.execute(sql, [id]).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(invalid());
    }
    Ok(())
}
