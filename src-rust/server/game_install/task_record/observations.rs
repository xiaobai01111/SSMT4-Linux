//! 只读数据库证明可保护任务编号或跳过已结束工序，不能授权访问缓存文件。

use super::{Header, decode_bound, invalid, legacy, load_legacy, stored};
use crate::server::{filesystem::storage_volume, task_cache};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use std::{fs::File, io};

// 离线迁移只判断是否有活动任务；终态历史不能授权认领复制件。
pub(crate) fn check_move(db: Option<&Connection>, id: i64, dir: &File) -> io::Result<()> {
    let source = db.map(|db| stored(db, id)).transpose()?.flatten();
    let source = match source {
        Some((text, mark)) => Some((text, mark.is_some())),
        None => legacy(dir)?.map(|(_, text)| (text, true)),
    };
    let Some((text, legacy)) = source else {
        return Ok(());
    };
    let header = Header::for_task(&text, id)?;
    // 旧日志未区分业务终态与结算回执，缺省时保留原搬迁规则。
    if header.terminal() && header.settled.unwrap_or(legacy) {
        return Ok(());
    }
    Err(io::Error::other(format!("未结束的游戏安装阻止主数据根迁移：{id}")))
}

// 连续号和雪花号有各自的末号算法，不能从已创建的分片数反推预约末尾。
#[derive(Deserialize)]
struct Range {
    id: i64,
    first_transfer: Option<i64>,
    #[serde(default)]
    transfer_count: usize,
    #[serde(default)]
    snowflake_transfers: bool,
}

fn range_end(id: i64, range: Range) -> io::Result<i64> {
    if range.id != id || id <= 0 {
        return Err(invalid());
    }
    match range.first_transfer {
        Some(first) if first > id => task_cache::range_end(first, range.transfer_count, range.snowflake_transfers),
        Some(_) => Err(invalid()),
        None => Ok(id),
    }
}

// 父记录的预约区间在缓存删除后仍有效；其他下载只占用自己的编号，不解析其正文。
pub(crate) fn high_water(db: &Connection) -> io::Result<i64> {
    let mut stmt = db.prepare("SELECT job_id,record FROM download_tasks WHERE kind='game'").map_err(io::Error::other)?;
    let mut rows = stmt.query([]).map_err(io::Error::other)?;
    let floor = "SELECT ifnull(max(job_id),0) FROM download_tasks";
    let mut highest: i64 = db.query_row(floor, [], crate::server::database::first_column).map_err(io::Error::other)?;
    while let Some(row) = rows.next().map_err(io::Error::other)? {
        let id = row.get(0).map_err(io::Error::other)?;
        let value = row.get_ref(1).map_err(io::Error::other)?;
        let text = value.as_str().map_err(io::Error::other)?;
        highest = highest.max(range_end(id, serde_json::from_str(text)?)?);
    }
    Ok(highest)
}

pub(crate) fn legacy_high_water(db: Option<&Connection>, id: i64, dir: &File) -> io::Result<i64> {
    if let Some(db) = db {
        let sql = "SELECT EXISTS(SELECT 1 FROM download_tasks WHERE job_id=?1 AND kind='game')";
        let present: bool = db.query_row(sql, [id], crate::server::database::first_column).map_err(io::Error::other)?;
        if present {
            return Ok(id);
        }
    }
    let Some((_, text)) = legacy(dir)? else {
        return Ok(id);
    };
    // 编号保留不授予派工或清理权限，也不因已搬盘的终态旧日志而复用编号。
    range_end(id, serde_json::from_str(&text)?)
}

pub(crate) fn members_retired(db: &Connection, id: i64, dir: &File) -> io::Result<bool> {
    Ok(archived(db, id, dir)? || legacy_completed(db, id, dir)?)
}

// 父目录一旦搬盘便不再借旧卷授权；其他同号任务也不能借游戏成功历史回避检查。
// 快照头只在任务长期凭据落盘后保存，历史又在其后提交；不解析任何过程文件。
fn archived(db: &Connection, id: i64, dir: &File) -> io::Result<bool> {
    let sql = "SELECT json_extract(t.record,'$.directory') FROM download_tasks t
        JOIN game_retirements r USING(job_id) JOIN install_history h USING(job_id)
        WHERE t.job_id=?1 AND t.kind='game' AND h.kind='game' AND h.phase='complete'
        AND h.release_id=json_extract(t.record,'$.game_id')
        AND json_type(t.record,'$.directory')='array'";
    let row: Option<String> = db.query_row(sql, [id], crate::server::database::first_column).optional().map_err(io::Error::other)?;
    let identity = row.and_then(|text| serde_json::from_str::<[u8; 16]>(&text).ok());
    match identity {
        Some(identity) => storage_volume::matches_packed(dir, identity),
        None => Ok(false),
    }
}

#[derive(Deserialize)]
struct LegacyParent {
    game_id: String,
    folder: String,
    // 对照旧历史使用实际结算的展示目录和总量，而非来源模板的当前值。
    phase: String,
    total: Option<i64>,
}

fn load_success_parent(db: &Connection, id: i64, dir: &File) -> io::Result<Option<LegacyParent>> {
    match stored(db, id)? {
        // 新父记录只有长期归档证明齐全才可略过；旧日志导入后仍承认原成功历史。
        Some((_, None)) => Ok(None),
        Some((text, Some(_))) => Ok(legacy_candidate(decode_bound(&text, id, dir).map(Some))),
        None => Ok(legacy_candidate(load_legacy(id, dir))),
    }
}

fn legacy_candidate(result: io::Result<Option<LegacyParent>>) -> Option<LegacyParent> {
    // 无法验证旧文件只意味着不能证明成功；继续原成员恢复，由它报告现场状态。
    result.unwrap_or(None)
}

fn legacy_completed(db: &Connection, id: i64, dir: &File) -> io::Result<bool> {
    let Some(parent) = load_success_parent(db, id, dir)? else {
        return Ok(false);
    };
    if !matches!(parent.phase.as_str(), "publishing" | "complete") {
        return Ok(false);
    }
    let sql = "SELECT EXISTS(SELECT 1 FROM install_history WHERE job_id=?1 AND kind='game'
        AND phase='complete' AND release_id=?2 AND display_name=?3 AND total_bytes IS ?4)";
    // 历史清理只移除可见索引；需比对原回执的游戏、展示位置及安装总量。
    let args = params![id, parent.game_id, parent.folder, parent.total];
    let found = db.query_row(sql, args, crate::server::database::first_column);
    found.map_err(io::Error::other)
}
