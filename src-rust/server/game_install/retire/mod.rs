//! 先冻结可回收的单件及其身份，成功提交后才能解绑。此后只重放 SQLite，不再解析过程记录。

mod capture;
pub(crate) use capture::snapshot as prepare;
mod release;
#[cfg(test)]
mod tests;

use crate::server::{database, filesystem::storage_volume, task_cache};
use rusqlite::{Connection, OptionalExtension};
use std::{fs::File, io, path::Path};

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "游戏任务退役凭据不符")
}

// 原名、文件类型和业务字段无法确权的单件保留，不把底层存储 I/O 故障当成扫描完成。
pub(crate) fn candidate<T>(value: io::Result<T>) -> io::Result<Option<T>> {
    match value {
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound
                    | io::ErrorKind::InvalidData
                    | io::ErrorKind::InvalidInput
                    | io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::NotADirectory
            ) || (e.kind() == io::ErrorKind::PermissionDenied && e.raw_os_error().is_none())
                || matches!(e.raw_os_error(), Some(libc::EXDEV | libc::ELOOP))
                || e.get_ref().is_some_and(|cause| cause.is::<task_cache::RecordNotRegular>()) =>
        {
            Ok(None)
        }
        other => other.map(Some),
    }
}

// 缺头、未处理完、已完成三个状态必须区分。即使清单为空，也不能凭行数判断是否做过快照。
fn state(db: &Connection, id: i64) -> io::Result<Option<bool>> {
    let row = db.query_row("SELECT done FROM game_retirements WHERE job_id=?1", [id], |r| r.get(0));
    row.optional().map_err(io::Error::other)
}

pub(crate) fn prepared(db: &Connection, id: i64) -> io::Result<bool> {
    Ok(state(db, id)?.is_some())
}

// 扫描只读终态；有清单不代表子写者的过程记录已经退役。
pub(super) fn finished(db: &Connection, id: i64) -> io::Result<bool> {
    Ok(state(db, id)? == Some(true))
}

// 介质和持久校验源均已提交；独占的任务写者已排空所有子工作，数据库行不能跨任务借用。
fn scope(db: &Connection, id: i64, task: &File) -> io::Result<Option<String>> {
    let sql = "SELECT json_extract(t.record,'$.attempt'), s.task_identity, json_extract(t.record,'$.directory')
        FROM download_tasks t
        JOIN game_installed_metadata m USING(job_id) JOIN game_media_snapshots s USING(job_id)
        WHERE t.job_id=?1 AND t.kind='game'
        AND json_extract(t.record,'$.phase') IN ('publishing','complete')
        AND json_extract(t.record,'$.plan_sha256')=m.plan_sha256 AND m.stage_name IS NULL
        AND m.plan_sha256=s.plan_sha256 AND m.integrity_sha256 IS s.integrity_sha256";
    let evidence = db.query_row(sql, [id], |row| row.try_into());
    let (attempt, directory, saved): (Option<String>, [u8; 16], String) = require(evidence, "长期元数据或介质快照与任务不符")?;
    if serde_json::from_str::<[u8; 16]>(&saved)? != directory || !storage_volume::matches_packed(task, directory)? {
        return Err(invalid());
    }
    Ok(attempt)
}

// 已完成时不再打开任务目录，换回同名缓存也不能再次授予释放权。
pub(crate) fn finish(root: &Path, id: i64) -> io::Result<()> {
    let database = database::for_user()?;
    let db = database.read_connection().map_err(io::Error::other)?;
    let done = state(db, id)?.ok_or_else(invalid)?;
    if done {
        return Ok(());
    }
    let (_, task) = task_cache::open_task(root, id)?;
    scope(db, id, &task)?;
    // 清单不等于成功。历史缺失、失败或曾被其他安装占用时，不能开始磁盘动作。
    authorize(db, id)?;
    release::drain(db, id, &task)
}

// 此时父头可仍是 publishing；成功来自与正式登记同一事务的历史，不依赖可见历史或游戏正文。
fn authorize(db: &Connection, id: i64) -> io::Result<()> {
    let sql = "SELECT 1 FROM download_tasks t JOIN install_history h USING(job_id)
        JOIN game_media_snapshots s USING(job_id) LEFT JOIN game_installations i USING(job_id)
        WHERE t.job_id=?1 AND t.kind='game' AND h.kind='game' AND h.phase='complete' AND h.error IS NULL
        AND h.release_id=json_extract(t.record,'$.game_id') AND h.display_name=json_extract(t.record,'$.folder')
        AND h.total_bytes IS json_extract(t.record,'$.total')
        AND NOT EXISTS(SELECT 1 FROM sophon_candidates WHERE job_id=?1)
        AND (i.job_id IS NULL OR (i.game_id=h.release_id AND i.plan_sha256=s.plan_sha256
        AND i.integrity_sha256 IS s.integrity_sha256))";
    let history = db.query_row(sql, [id], |_| Ok(()));
    require(history, "缺少与退役任务一致的成功结算历史")
}

// 没有匹配凭据和数据库访问故障采用不同错误种类；后者保留驱动原始原因。
fn require<T>(row: rusqlite::Result<T>, reason: &'static str) -> io::Result<T> {
    match row {
        Err(rusqlite::Error::QueryReturnedNoRows) => Err(io::Error::new(io::ErrorKind::InvalidData, reason)),
        other => other.map_err(io::Error::other),
    }
}
