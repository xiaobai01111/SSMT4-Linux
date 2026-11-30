//! 宿主拥有下载服务锁之后才恢复维护回执；旧运行记录不能授权再次卸载或执行规则。
use super::{Maintenance, Worklist};
use crate::server::{
    database::Database,
    metadata::history::{Changes, Key, Pending},
};
use rusqlite::params;
use std::io;

impl Worklist {
    // 同一代可以反复校验；每次受理都取得新的操作号。
    pub(super) fn begin(db: &Database, game: (&str, i64), report: &Maintenance) -> io::Result<i64> {
        let conn = db.read_connection().map_err(io::Error::other)?;
        let body = serde_json::to_string(report)?;
        let sql = "INSERT INTO game_maintenance_runs(game,job_id,revision,report,updated_ms)
            VALUES (?1,?2,?3,?4,CAST(unixepoch('subsec')*1000 AS INTEGER))";
        let values = params![game.0, game.1, report.revision, body];
        let _inserted = conn.execute(sql, values).map_err(io::Error::other)?;
        Ok(conn.last_insert_rowid())
    }

    // 精确更新本次操作。安装号相同的后来操作不能收到这个工人的样本。
    pub(super) fn save(db: &mut Database, run: i64, report: &Maintenance) -> io::Result<Option<Pending>> {
        let body = serde_json::to_string(report)?;
        let sql = "UPDATE game_maintenance_runs SET report=?2,updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
            WHERE run_id=?1 AND json_extract(report,'$.phase')='running'";
        let values = params![run, body];
        // 运行中的采样是易失状态，只把最终结算签入长期归档。
        if report.phase == "running" {
            let conn = db.read_connection().map_err(io::Error::other)?;
            let updated = conn.execute(sql, values).map_err(io::Error::other)?;
            if updated != 1 {
                return Err(io::Error::other("游戏维护回执缺失或已经结算"));
            }
            return Ok(None);
        }
        let change = db
            .write_transaction(|tx| {
                let before = Changes::track(tx, Key::Maintenance(run))?;
                let updated = tx.execute(sql, values)?;
                if updated != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows.into());
                }
                Ok(before.prepare_commit(tx)?)
            })
            .map_err(io::Error::other)?;
        Ok(Some(change))
    }

    pub(in crate::server::game_install::service) fn restore(db: &mut Database) -> io::Result<Self> {
        // 不能将丢失的最终回执推断为成功，也不能把上次操作永久显示为正在执行。
        // 上一次宿主留下的 running 须在同一写事务中结算，随后才读最近一代给界面。
        let change = db
            .write_transaction(|tx| {
                let before = Changes::interrupted(tx)?;
                let interrupt = "UPDATE game_maintenance_runs SET report=json_set(report,'$.phase','interrupted',
                    '$.error','宿主退出前未记录最终结果，请核对当前状态。'),updated_ms=CAST(unixepoch('subsec')*1000 AS INTEGER)
                    WHERE json_extract(report,'$.phase')='running'";
                let _updated = tx.execute(interrupt, [])?;
                Ok(before.prepare_commit(tx)?)
            })
            .map_err(io::Error::other)?;
        change.finish(db)?;
        let conn = db.read_connection().map_err(io::Error::other)?;
        // 只显示当前代最近的报告，旧代留在数据库供诊断。
        let latest = "SELECT r.game,r.report,r.revision FROM game_maintenance_runs r
            JOIN (SELECT game,max(run_id) AS last FROM game_maintenance_runs GROUP BY game) latest ON latest.last=r.run_id
            WHERE NOT EXISTS(SELECT 1 FROM install_history h WHERE h.kind='game' AND h.release_id=r.game AND h.job_id>r.job_id)";
        let mut stmt = conn.prepare(latest).map_err(io::Error::other)?;
        let rows = stmt.query_map([], |row| row.try_into()).map_err(io::Error::other)?;
        let mut work = Self::default();
        for row in rows {
            let (game, raw, revision): (String, String, String) = row.map_err(io::Error::other)?;
            let mut report: Maintenance = serde_json::from_str(&raw)?;
            // 修订号从同一行的正式字段恢复，避免展示旧 JSON 快照中的标签。
            report.revision = revision;
            work.reports.insert(game, report);
        }
        Ok(work)
    }
}
