//! 受管补回复用更新队列与缓存，但必须用自己的安装证据取得空槽写入权。

mod evidence;
mod publication;
mod work;

use super::{
    FilePage, Pending, Service, State, Worklist,
    progress::{Progress, Stage},
    require_game, store, worker,
};
use crate::server::game_install::{
    external_update::{self, RepairScan},
    guard,
    registry::{self, Installed},
};
use evidence::Proof;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::{
    fs::File,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
};

// 未冻结发行版本时不展示缺件计数，以免把证据不足误显示为零缺件。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::server::game_install::service) struct Summary {
    job_id: String,
    token: String,
    phase: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing_files: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    download_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<Progress>,
}

pub(in crate::server::game_install::service) fn summary(
    db: &Connection,
    row: &Installed,
    updates: &super::Worklist,
) -> io::Result<Option<Summary>> {
    // 同一游戏可能换过安装；只展示属于当前登记 job_id 的补回记录。
    let sql = "SELECT token,phase,repair,NULLIF(version,''),added,download_bytes,error
        FROM game_directory_updates WHERE game_id=?1 AND job_id=?2 AND current=1 AND repair IS NOT NULL";
    db.query_row(sql, (&row.game_id, row.job_id), |r| {
        let (token, phase, kind, version, count, bytes, error): (_, String, String, Option<String>, i64, _, _) = r.try_into()?;
        // 进度属于当前工人的令牌，不能给刚开始排队或已经结算的检查沿用。
        let progress = updates.live.as_ref().filter(|(active, _)| active == &token && matches!(phase.as_str(), "checking" | "applying"));
        let phase = repair_phase(kind, phase, count);
        Ok(Summary {
            // 与 IPC 的任务编号约定一致，避免在 JavaScript 中把整数截断。
            job_id: row.job_id.to_string(),
            token,
            phase,
            missing_files: version.as_ref().map(|_| count),
            download_bytes: version.as_ref().map(|_| bytes),
            version,
            error,
            progress: progress.map(|(_, frame)| frame.clone()),
        })
    })
    .optional()
    .map_err(io::Error::other)
}

// 历史记录保留实际阶段；零差异完成只在报告中显示为健康。
fn repair_phase(kind: String, phase: String, count: i64) -> String {
    match (kind.as_str(), phase.as_str(), count) {
        ("managed", "complete", 0) => "healthy".into(),
        ("managed", _, _) => phase,
        _ => kind,
    }
}

fn stale() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "补回计划、安装目录或发布版本已改变，请重新检查")
}

fn registered(db: &Connection, (game, id): (&str, i64)) -> io::Result<Installed> {
    registry::lookup(db, game)?.filter(|row| row.job_id == id).ok_or_else(stale)
}

// 从接单到写回终态都保留游戏租约，卸载和登记修复无法插入队列空档。
pub(super) struct Work {
    row: Installed,
    token: String,
    apply: bool,
    cancel: Arc<AtomicBool>,
    _lease: File,
}

impl Service {
    // 预览要重新取证；确认则只改变已经冻结的令牌状态。
    pub(crate) fn repair_preview(&self, target: (&str, i64)) -> io::Result<()> {
        self.submit_repair(target, None)
    }

    pub(crate) fn repair_apply(&self, target: (&str, i64), token: &str) -> io::Result<()> {
        self.submit_repair(target, Some(token))
    }

    fn submit_repair(&self, target: (&str, i64), token: Option<&str>) -> io::Result<()> {
        let (game, _) = target;
        require_game(game)?;
        let lease = guard::game(game)?;
        // 先拿跨进程租约，再检查宿主状态，避免等待锁时阻塞工人结算。
        let mut state = self.lock()?;
        state.require_open()?;
        if state.game(game).is_some() || state.maintenance.running(game) {
            return Err(guard::busy());
        }
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let row = registered(db, target)?;
        let apply = token.is_some();
        let token = match token {
            Some(token) => authorize(db, target, token)?,
            None => start_check(&mut state, target, &row.quality)?,
        };
        // 持久状态提交成功后才交给工人，失败不会留下可异步执行的内存操作。
        state.external_updates.pending.push_back(Pending::Repair(Work {
            row,
            token,
            apply,
            cancel: Arc::new(AtomicBool::new(false)),
            _lease: lease,
        }));
        // 两种动作共用工人；唤醒条件不依赖窗口的下次轮询。
        self.wake.notify_all();
        Ok(())
    }

    // 分页只读冻结的差异，不接受前端提交目标、摘要或本地目录。
    pub(crate) fn repair_files(&self, target: (&str, i64), token: &str, offset: u32) -> io::Result<FilePage> {
        require_game(target.0)?;
        let state = self.lock()?;
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let row = registered(db, target)?;
        let report = summary(db, &row, &state.external_updates)?.filter(|report| report.token == token).ok_or_else(stale)?;
        // 版本未验收时没有可分页的冻结差异，不把它当作空列表。
        let total = report.missing_files.ok_or_else(stale)?;
        let items = store::changes(db, token, (offset.into(), 100))?.into_iter().map(Into::into).collect();
        Ok(FilePage { items, total })
    }

    // 取消只接受当前令牌，不撤销已通过验证的发布。
    pub(crate) fn repair_cancel(&self, target: (&str, i64), token: &str) -> io::Result<()> {
        require_game(target.0)?;
        let mut state = self.lock()?;
        state.require_open()?;
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let row = registered(db, target)?;
        let report = summary(db, &row, &state.external_updates)?.filter(|report| report.token == token).ok_or_else(stale)?;
        match report.phase.as_str() {
            "checking" | "applying" => {
                // 已派发的令牌由工人结算，不能先撤掉它持有的缓存。
                state.external_updates.repair_stop(token).ok_or_else(stale)?.store(true, Relaxed);
            }
            "ready" | "interrupted" => {
                // 无活动工人时持久撤销令牌，之后才通知回收私有介质。
                result(db, (token, &report.phase), ("failed", "cancelled", None))?;
                self.queue_update_retirement(&mut state);
            }
            _ => return Err(stale()),
        }
        Ok(())
    }
}

fn authorize(db: &Connection, (game, id): (&str, i64), token: &str) -> io::Result<String> {
    // 中断只准用同一令牌续作，不生成第二次发布意图。
    store::change(
        db,
        "UPDATE game_directory_updates SET phase='applying',error=NULL
        WHERE game_id=?1 AND job_id=?2 AND token=?3 AND current=1 AND repair='managed' AND phase IN ('ready','interrupted')",
        params![game, id, token],
    )?;
    Ok(token.to_owned())
}

fn start_check(state: &mut State, (game, id): (&str, i64), quality: &str) -> io::Result<String> {
    let token = uuid::Uuid::new_v4().simple().to_string();
    // 替换上一轮摘要与登记新检查必须原子提交，失败仍保留旧令牌。
    state
        .receipts
        .write_transaction(|tx| {
            tx.execute("UPDATE game_directory_updates SET current=0 WHERE game_id=?1 AND current=1", [game])?;
            let queued = tx.execute(
                "INSERT INTO game_directory_updates(token,game_id,job_id,phase,quality,repair)
                VALUES(?1,?2,?3,'checking',?4,'managed')",
                params![token, game, id, quality],
            )?;
            Ok(queued)
        })
        .map_err(io::Error::other)?;
    Ok(token)
}

impl Worklist {
    fn repair_stop(&self, token: &str) -> Option<&AtomicBool> {
        // 移交与查找共用同一把锁；先看已交给工人的操作，再看未领取的队列项。
        if let Some((active, stop)) = &self.live_repair
            && active == token
        {
            return Some(stop.as_ref());
        }
        self.pending.iter().find_map(|work| match work {
            Pending::Repair(work) if work.token == token => Some(work.cancel.as_ref()),
            _ => None,
        })
    }
}

// 按原阶段写终态，已过期的工人不能覆盖新的检查。
fn result(db: &Connection, (token, from): (&str, &str), (phase, kind, error): (&str, &str, Option<&str>)) -> io::Result<()> {
    store::change(
        db,
        "UPDATE game_directory_updates SET phase=?3,repair=?4,error=?5
        WHERE token=?1 AND phase=?2 AND current=1 AND repair IS NOT NULL",
        params![token, from, phase, kind, error],
    )
}

// 取消与宿主关闭共用轮询点，终态由工作线程根据请求来源区分。
fn running(stop: &dyn Fn() -> bool) -> io::Result<()> {
    if stop() { Err(io::Error::new(io::ErrorKind::Interrupted, "补回已中断，请重新检查或继续原计划")) } else { Ok(()) }
}
