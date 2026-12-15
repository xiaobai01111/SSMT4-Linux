//! 已安装功能先获得独立依据，之后才快照可释放介质和可退役日志；这三者不是同一类文件。
use super::{Database, Publication, Record, cache_scan, database, invalid, task_cache, task_record};
use crate::server::filesystem::FileMark;
use crate::server::game_install::{installed_metadata, retire};
use rusqlite::Connection;
use std::{fs::File, io, path::Path, time::SystemTime};

fn capture((db, root): (&Connection, &Path), (record, ended): (&Record, SystemTime), progress: Option<&FileMark>) -> io::Result<()> {
    // 两份快照都须早于删除。崩溃后已有的快照不可从后来占据同名位置的文件重新生成。
    cache_scan::snapshot(db, root, (record, ended))?;
    // 即使介质快照已提交，日志索引写入失败也不能继续退役。
    retire::prepare(db, root, (record.id, progress))?;
    Ok(())
}

pub(in crate::server::game_install) fn prepare_retirement(id: i64, summary: &Publication) -> io::Result<()> {
    let root = task_cache::root()?;
    let (_, dir) = task_cache::open_task(&root, id)?;
    let db = database::for_user()?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    let record: Record = task_record::load_from(conn, id, &dir)?.ok_or_else(invalid)?;
    record.validate(id)?;
    if record.phase != "publishing" || record.settled {
        return Err(invalid());
    }
    // 回收只接受本轮持有的印记。同名替代物即使格式正确也不重新认领。
    capture((conn, &root), (&record, SystemTime::now()), summary.mark.as_ref())
}

fn recover_job(root: &Path, db: &Database, (dir, record): (&File, &Record)) -> io::Result<()> {
    let conn = db.read_connection().map_err(io::Error::other)?;
    if record.phase != "complete" || !record.settled || !record.matches_history(conn)? {
        return Err(invalid());
    }
    // 已做过快照的任务可直接重放解绑，不再打开旧计划或下载日志。
    if !retire::prepared(conn, record.id)? {
        if !installed_metadata::migrate(db, record.id, dir)? {
            return Ok(());
        }
        let ended = task_record::updated_at(conn, record.id, dir)?.ok_or_else(invalid)?;
        capture((conn, root), (record, ended), None)?;
    }
    retire::finish(root, record.id)
}

pub(super) fn recover(root: &Path, db: &Database, task: (&File, &Record)) {
    // 单款旧游戏缺卷或证据不全时保留现场，不使整台下载宿主无法使用。
    if let Err(error) = recover_job(root, db, task) {
        crate::logging::business::recovery("game_install", Some(task.1.id), &error.to_string());
    }
}
