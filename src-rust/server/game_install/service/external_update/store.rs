//! 摘要与页表原子发布；重启只修正阶段，不接回已受理的发布任务。

use super::{FilePage, Summary, stale};
use crate::server::{
    database::{Database, first_column},
    game_install::{
        external_update::{Change, Delta},
        imports,
        manifest::Plan,
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::io;

// 缓存目录身份和计划摘要都须匹配；只有任务号不能认领同名替换的缓存。
#[derive(Serialize, Deserialize)]
pub(super) struct Cache {
    pub(super) id: i64,
    pub(super) directory: [u8; 16],
    pub(super) sha256: String,
    pub(super) assets: Vec<usize>,
}

// 轮询不解析完整计划，只读取常量大小的最新头。
const SUMMARY: &str = "SELECT token,phase,quality,version,download_bytes,added,replaced,error
    FROM game_directory_updates WHERE game_id=?1 AND job_id=?2 AND current=1 AND repair IS NULL";

pub(super) fn summary(db: &Connection, (game, job): (&str, i64)) -> io::Result<Option<Summary>> {
    db.query_row(SUMMARY, params![game, job], |r| {
        let (token, phase, quality, version, download_bytes, added, replaced, error) = r.try_into()?;
        let (error_code, error) = report_error(error);
        Ok(Summary { token, phase, quality, version, download_bytes, added, replaced, error, error_code, progress: None })
    })
    .optional()
    .map_err(io::Error::other)
}

fn report_error(error: Option<String>) -> (Option<&'static str>, Option<String>) {
    // 已归类的问题同时投影文案和业务码；未知诊断保留原文。
    match error.as_deref().and_then(imports::update_issue) {
        Some((code, message)) => (Some(code), Some(message.into())),
        None => (None, error),
    }
}

pub(super) fn begin(db: &mut Database, (game, job): (&str, i64), (token, quality): (&str, &str)) -> io::Result<()> {
    // 替换旧令牌和受理检查同一事务提交；窗口不会看见空档或能确认两个计划。
    db.write_transaction(|tx| {
        let _superseded = tx.execute("UPDATE game_directory_updates SET current=0 WHERE game_id=?1 AND current=1", [game])?;
        let _accepted = tx.execute(
            "INSERT INTO game_directory_updates(token,game_id,job_id,phase,quality) VALUES(?1,?2,?3,'checking',?4)",
            params![token, game, job, quality],
        )?;
        Ok(())
    })
    .map_err(io::Error::other)
}

pub(super) fn authorize(db: &Connection, (game, job): (&str, i64), token: &str) -> io::Result<()> {
    // 就算游戏匹配，也只能确认当前这一代已冻结的差异；失败的检查没有执行权。
    change(
        db,
        "UPDATE game_directory_updates SET phase='applying',error=NULL
        WHERE game_id=?1 AND job_id=?2 AND token=?3 AND current=1 AND repair IS NULL AND phase IN ('ready','interrupted')",
        params![game, job, token],
    )
}

pub(super) fn mark_publishing(db: &Connection, token: &str) -> io::Result<()> {
    // 预检不触发此边界；标记之后只能使用同一令牌继续。
    change(db, "UPDATE game_directory_updates SET publishing=1 WHERE token=?1 AND phase='applying' AND current=1", [token])
}

pub(super) fn settle(db: &Connection, (token, (from, to)): (&str, (&str, &str)), error: Option<&str>) -> io::Result<()> {
    change(
        db,
        "UPDATE game_directory_updates SET phase=?3,error=?4 WHERE token=?1 AND phase=?2 AND current=1",
        params![token, from, to, error],
    )
}

pub(super) fn checked(db: &mut Database, (token, plan): (&str, &Plan), (delta, cache): (&Delta, Option<&Cache>)) -> io::Result<()> {
    // 零差异已经逐文件验完，不必再确认和重读整棵树；缺失的空文件仍然算新增。
    // SQLite 整数有符号；超出可持久化范围的计划不能发布给用户确认。
    let bytes = i64::try_from(delta.download_bytes).map_err(io::Error::other)?;
    let total = i64::try_from(delta.changes.len()).map_err(io::Error::other)?;
    let added = i64::try_from(delta.changes.iter().filter(|change| !change.is_replacement()).count()).map_err(io::Error::other)?;
    let payload = cache.map(serde_json::to_string).transpose()?;
    db.write_transaction(|tx| {
        let updated = tx.execute(
            "UPDATE game_directory_updates
            SET phase=CASE WHEN ?4=0 AND ?5=0 THEN 'complete' ELSE 'ready' END,
                version=?2,download_bytes=?3,added=?4,replaced=?5,payload=?6,target_sha256=?7
            WHERE token=?1 AND phase='checking' AND current=1",
            params![token, plan.version, bytes, added, total - added, payload, plan.target_sha256],
        )?;
        if updated != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows.into());
        }
        let mut insert = tx.prepare("INSERT INTO game_directory_update_changes(token,ordinal,change) VALUES(?1,?2,?3)")?;
        // 序号范围已随总数检查；此后没有中间计数转换，也不会出现空页。
        for (index, change) in (0i64..).zip(&delta.changes) {
            let json = serde_json::to_string(change).map_err(io::Error::other)?;
            let _stored = insert.execute(params![token, index, json])?;
        }
        Ok(())
    })
    .map_err(io::Error::other)
}

pub(super) fn load(db: &Connection, token: &str) -> io::Result<(Cache, Delta, bool)> {
    let (mut cache, download_bytes, total, publishing) = payload(db, token)?;
    let changes = changes(db, token, (0, i64::MAX))?;
    if changes.len() != total {
        return Err(stale());
    }
    let delta = Delta { assets: std::mem::take(&mut cache.assets), changes, download_bytes };
    Ok((cache, delta, publishing))
}

// 回收权限只需要确认原介质序号；旧的逐文件预像不供下载缓存复用。
pub(super) fn payload(db: &Connection, token: &str) -> io::Result<(Cache, u64, usize, bool)> {
    let sql = "SELECT payload,download_bytes,added+replaced,publishing FROM game_directory_updates WHERE token=?1";
    let (payload, bytes, total, publishing): (String, i64, i64, bool) =
        db.query_row(sql, [token], |r| r.try_into()).map_err(io::Error::other)?;
    // 磁盘计数不能因转换而变成另一份较小的预览。
    let bytes = u64::try_from(bytes).map_err(io::Error::other)?;
    let total = usize::try_from(total).map_err(io::Error::other)?;
    Ok((serde_json::from_str(&payload)?, bytes, total, publishing))
}

pub(super) fn page(db: &Connection, summary: Summary, offset: u32) -> io::Result<FilePage> {
    // 起点按主键定位，不为靠后的页扫描或解析前面的文件。
    let page = changes(db, &summary.token, (offset.into(), 100))?;
    Ok(FilePage { items: page.into_iter().map(Into::into).collect(), total: summary.added + summary.replaced })
}

pub(super) fn changes(db: &Connection, token: &str, (offset, limit): (i64, i64)) -> io::Result<Vec<Change>> {
    let sql = "SELECT change FROM game_directory_update_changes WHERE token=?1 AND ordinal>=?2 ORDER BY ordinal LIMIT ?3";
    let mut rows = db.prepare(sql).map_err(io::Error::other)?;
    let mapped = rows.query_map(params![token, offset, limit], first_column::<String>).map_err(io::Error::other)?;
    mapped.map(|raw| serde_json::from_str(&raw.map_err(io::Error::other)?).map_err(io::Error::other)).collect()
}

pub(in crate::server::game_install::service) fn restore(db: &Connection) -> io::Result<()> {
    // 已确认但未看到最终校验回执，只能显式重试原包；检查未走到确认阶段则可重新检查。
    let sql = "UPDATE game_directory_updates
        SET phase=CASE phase WHEN 'checking' THEN 'failed' ELSE 'interrupted' END,
            error='宿主退出前未完成，请手动重试。'
        WHERE current=1 AND phase IN ('checking','applying')";
    let _restored = db.execute(sql, []).map_err(io::Error::other)?;
    Ok(())
}

pub(super) fn retirement(db: &Connection) -> io::Result<Vec<String>> {
    // 先隔离旧授权再尝试回收；显式重检不必覆盖旧传输的日志。
    let sql = "SELECT token FROM game_directory_updates WHERE payload IS NOT NULL
        AND (current=0 OR phase IN ('complete','failed'))";
    let mut query = db.prepare(sql).map_err(io::Error::other)?;
    let rows = query.query_map([], first_column::<String>).map_err(io::Error::other)?;
    rows.collect::<rusqlite::Result<Vec<_>>>().map_err(io::Error::other)
}

pub(super) fn prune(db: &Connection) -> io::Result<()> {
    // 再检查期间留一份已验证版本的历史收据；已换代的分页和旧失败头不是收据。
    let sql = "DELETE FROM game_directory_updates AS old WHERE old.current=0 AND old.payload IS NULL AND
        (old.phase<>'complete' OR NOT EXISTS(SELECT 1 FROM game_directory_imports i WHERE i.game_id=old.game_id AND i.job_id=old.job_id)
        OR EXISTS(SELECT 1 FROM game_directory_updates newer WHERE newer.game_id=old.game_id AND newer.job_id=old.job_id
            AND newer.phase='complete' AND newer.rowid>old.rowid))";
    let _pruned = db.execute(sql, []).map_err(io::Error::other)?;
    // 已换代的变化不再供分页；剩下的介质证据只能用于私有缓存回收。
    let pages = "DELETE FROM game_directory_update_changes WHERE token IN (
        SELECT token FROM game_directory_updates WHERE current=0)";
    let _discarded = db.execute(pages, []).map_err(io::Error::other)?;
    Ok(())
}

pub(super) fn retired(db: &Connection, token: &str) -> io::Result<()> {
    change(db, "UPDATE game_directory_updates SET payload=NULL WHERE token=?1 AND (current=0 OR phase IN ('complete','failed'))", [token])
}

pub(super) fn change(db: &Connection, sql: &str, params: impl rusqlite::Params) -> io::Result<()> {
    // 条件更新不能静默命中过期操作；没有恰好一行就退回给最初的调用者。
    let changed = db.execute(sql, params).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(stale());
    }
    Ok(())
}
