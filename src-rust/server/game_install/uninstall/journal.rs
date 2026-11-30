//! 每次短事务都重新匹配完整安装登记及成功历史；
//! 耗时清理不占用 SQLite 写锁。

use super::{Installed, conflict, disk::Id};
use crate::server::{
    database::Database,
    game_install::{installed_metadata::recovery, manifest},
    metadata,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{io, path::Path};

// 相同的路径可以被重建；三个身份分别绑定实际父目录、原发布标记和隔离主体。
pub(super) struct Intent {
    pub token: String,
    pub parent: Id,
    pub receipt: Id,
    pub body: Id,
    pub phase: String,
}

pub(super) struct Store<'a> {
    pub db: &'a mut Database,
    pub row: &'a Installed,
}

// 仅主键相同不够：旧窗口不能卸载重装后的同一游戏，损坏的登记也不能继承旧授权。
fn authorize(db: &Connection, r: &Installed) -> rusqlite::Result<()> {
    let sql = "SELECT 1 FROM game_installations g
        WHERE g.job_id=?1 AND g.game_id=?2 AND g.folder=?3 AND g.channel=?4 AND g.quality=?5
        AND g.version=?6 AND g.entry=?7 AND g.plan_sha256=?8
        AND (EXISTS (SELECT 1 FROM install_history h WHERE h.job_id=g.job_id AND h.release_id=g.game_id AND h.phase='complete' AND h.kind='game')
          OR EXISTS (SELECT 1 FROM game_installation_proofs p WHERE p.job_id=g.job_id))";
    db.query_row(sql, params![r.job_id, r.game_id, r.folder, r.channel, r.quality, r.version, r.entry, r.plan_sha256], |_| Ok(()))
}

pub(super) fn current(conn: &Connection, row: &Installed) -> io::Result<Option<Intent>> {
    authorize(conn, row).map_err(|e| io::Error::other(format!("游戏登记、任务编号或完成历史不符：{e}")))?;
    let sql = "SELECT token,parent_id,receipt_id,body_id,phase FROM game_removals WHERE job_id=?";
    let intent = conn
        .query_row(sql, [row.job_id], |r| {
            let (token, parent, receipt, body, phase) = r.try_into()?;
            Ok(Intent { token, parent, receipt, body, phase })
        })
        .optional()
        .map_err(io::Error::other)?;
    if intent.as_ref().is_some_and(|i| !manifest::hex(&i.token, 32)) {
        return Err(conflict());
    }
    Ok(intent)
}

impl Store<'_> {
    pub fn load(&mut self) -> io::Result<Option<Intent>> {
        current(self.db.read_connection().map_err(io::Error::other)?, self.row)
    }

    // 写锁内复核归属，同时要求预计的一行确实发生了变化。
    // 零行不是幂等成功。
    fn change(&mut self, write: impl FnOnce(&Connection, i64) -> rusqlite::Result<usize>) -> io::Result<()> {
        self.db
            .write_transaction(|tx| {
                authorize(tx, self.row)?;
                if write(tx, self.row.job_id)? != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows.into());
                }
                Ok(())
            })
            .map_err(io::Error::other)
    }

    pub fn begin(&mut self, data: &Path, (parent, receipt, body): (Id, Id, Id)) -> io::Result<Intent> {
        let sql = "INSERT INTO game_removals(job_id,token,parent_id,receipt_id,body_id,phase)
            VALUES(?1,lower(hex(randomblob(16))),?2,?3,?4,'prepared')";
        self.db
            .write_transaction(|tx| {
                authorize(tx, self.row)?;
                prepare_removal(data, tx, self.row)?;
                let inserted = tx.execute(sql, params![self.row.job_id, parent, receipt, body])?;
                if inserted != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows.into());
                }
                Ok(())
            })
            .map_err(io::Error::other)?;
        // 只有已提交的凭据可以改名；数据库提交失败时尚未动过磁盘。
        self.load()?.ok_or_else(conflict)
    }

    // 比较旧阶段和本次随机令牌，滞后的工作者不能把另一次请求推进到下一屏障。
    pub fn advance(&mut self, i: &mut Intent, next: &str) -> io::Result<()> {
        let sql = "UPDATE game_removals SET phase=?1 WHERE job_id=?2 AND token=?3 AND phase=?4";
        let updated = self.change(|db, job| db.execute(sql, params![next, job, i.token, i.phase]));
        updated?;
        i.phase.clear();
        i.phase.push_str(next);
        Ok(())
    }

    pub fn finish(&mut self, intent: &Intent) -> io::Result<()> {
        // 外键只级联卸载意图及还原证明。
        // 终态历史、其他游戏和受管组件均不参与本事务。
        let sql = "DELETE FROM game_installations WHERE job_id=?1 AND EXISTS
            (SELECT 1 FROM game_removals WHERE job_id=?1 AND token=?2 AND phase='empty')";
        let change = metadata::prepared_deletion(recovery::KIND, &recovery::key(&self.row.game_id, self.row.job_id))?;
        let removed = self.change(|db, job| db.execute(sql, params![job, intent.token]));
        removed.map_err(|e| io::Error::new(e.kind(), format!("本体已隔离清理，撤销游戏登记失败；请重试卸载：{e}")))?;
        let Some(id) = change else { return Ok(()) };
        // 同一游戏可能后来重装，只禁止本次任务号继续存在。
        let conn = self.db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
        let game = crate::server::game_install::registry::lookup(conn, &self.row.game_id).map_err(metadata::unprotected)?;
        if game.is_some_and(|row| row.job_id == self.row.job_id) {
            return Err(metadata::unprotected(conflict()));
        }
        metadata::finish(Some(id), None)
    }
}

fn prepare_removal(data: &Path, tx: &Connection, row: &Installed) -> io::Result<()> {
    // 恢复库只准备已跟踪键的删除；卸载仍须持有原登记和本体授权。
    let key = recovery::key(&row.game_id, row.job_id);
    metadata::prepare_deletion((recovery::KIND, &key), || recovery::value((data, tx), &row.game_id, None)?.ok_or_else(conflict))
}
