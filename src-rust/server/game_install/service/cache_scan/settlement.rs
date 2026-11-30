//! 只用持久终态决定介质是否释放。
//! 业务库忙碌、缺失或不一致时仍可盘点已识别的文件。

use super::{CacheDeployment, Inventory, Record, Usage};
use crate::server::game_install::manifest::{Install, Plan};
use rusqlite::{Connection, OptionalExtension, params};
use std::{io, time::SystemTime};

pub(super) fn usage(
    (record, plan): (&Record, &Plan),
    (deploy, ended): (Option<&CacheDeployment>, Option<SystemTime>),
    out: &mut Inventory,
) -> Usage {
    match record.phase.as_str() {
        "publishing" => Usage::RecoveryRequired,
        "complete" | "failed" | "cancelled" => match released((record, plan), deploy, out) {
            Ok(true) => Usage::Released(ended),
            Ok(false) => Usage::RecoveryRequired,
            Err(error) => {
                out.issues.push(format!("游戏安装 {}：{error}", record.id));
                Usage::RecoveryRequired
            }
        },
        _ => Usage::InUse,
    }
}

fn released((record, plan): (&Record, &Plan), deploy: Option<&CacheDeployment>, out: &Inventory) -> io::Result<bool> {
    if !record.settled {
        // 终态字样可以先于持久结算落盘，不能单独授予释放权。
        return Ok(false);
    }
    // 已执行但未成功的交互向导可能需要整套原安装介质排查或恢复。
    if record.attempt.is_some() && record.phase != "complete" {
        return Ok(false);
    }
    let db = out.database().ok_or_else(|| out.database_error())?;
    // 与启动恢复使用同一份数据库历史核对，包括可见列表已清空的任务。
    if !record.matches_history(db)? {
        return Ok(false);
    }
    if matches!(plan.install, Install::Blocks { .. }) && pending_blocks(db, record.id)? {
        return Ok(false);
    }
    if record.phase != "complete" {
        return Ok(true);
    }
    let Some(digest) = deploy.and_then(CacheDeployment::published_digest) else {
        return Ok(false);
    };
    published(db, record, Some(digest))
}

pub(super) fn complete(db: &Connection, record: &Record, integrity: Option<&str>) -> io::Result<bool> {
    // V15 无需恢复冻结计划来确定任务类型。任何残留块依赖都继续保护整组介质。
    Ok(record.phase == "complete"
        && record.settled
        && record.matches_history(db)?
        && !pending_blocks(db, record.id)?
        && published(db, record, integrity)?)
}

fn pending_blocks(db: &Connection, id: i64) -> io::Result<bool> {
    // Sophon 检查点随终态事务释放。看见残余行须先完成原恢复流程。
    let found = db.query_row("SELECT EXISTS(SELECT 1 FROM sophon_candidates WHERE job_id=?1)", [id], |row| row.get::<_, bool>(0));
    found.map_err(io::Error::other)
}

fn published(db: &Connection, record: &Record, digest: Option<&str>) -> io::Result<bool> {
    let sql = "SELECT plan_sha256,integrity_sha256 FROM game_installations WHERE game_id=?1 AND job_id=?2";
    let row: Option<(String, Option<String>)> = db
        .query_row(sql, params![record.game_id, record.id], |row| {
            let plan = row.get(0)?;
            let index = row.get(1)?;
            Ok((plan, index))
        })
        .optional()
        .map_err(io::Error::other)?;
    // 卸载后的成功历史仍有效。
    // 仍在册的安装必须持有本次部署所登记的独立基线。
    Ok(row.is_none_or(|(plan, index)| Some(&plan) == record.plan_sha256.as_ref() && index.as_deref() == digest))
}
