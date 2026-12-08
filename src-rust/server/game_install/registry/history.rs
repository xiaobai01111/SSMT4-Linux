//! 游戏终态与组件共用业务库的只追加索引，旧恢复库不再接收归档副本。
use super::Plan;
use crate::server::database;
use rusqlite::{Connection, params};
use std::io;

pub(super) struct History<'a> {
    pub(super) id: i64,
    game: &'a str,
    name: &'a str,
    phase: &'a str,
    total: Option<i64>,
    error: Option<&'a str>,
}

impl<'a> History<'a> {
    pub(super) fn complete(id: i64, plan: &'a Plan) -> io::Result<Self> {
        // SQLite INTEGER 有符号；不能截断下载中心显示的尺寸。
        let total = i64::try_from(plan.total_size).map_err(io::Error::other)?;
        Ok(Self { id, game: &plan.game_id, name: &plan.folder, phase: "complete", total: Some(total), error: None })
    }

    pub(super) fn save(&self, db: &Connection) -> rusqlite::Result<()> {
        let values = params![self.id, self.game, self.name, self.phase, self.total, self.error];
        let insert = "INSERT INTO install_history(job_id,kind,release_id,display_name,phase,total_bytes,error)
            VALUES(?1,'game',?2,?3,?4,?5,?6) ON CONFLICT(job_id) DO NOTHING";
        if db.execute(insert, values)? == 1 {
            return Ok(());
        }
        // NULL 在错误消息与尺寸中有意义，不能把它当作通配符，也不能把失败改成成功。
        db.query_row(
            "SELECT 1 FROM install_history WHERE job_id=?1 AND kind='game' AND release_id=?2
            AND display_name=?3 AND phase=?4 AND total_bytes IS ?5 AND error IS ?6",
            values,
            |_| Ok(()),
        )
    }
}

pub(crate) fn terminal(identity: (i64, &str, &str), phase: &str, result: (Option<i64>, Option<&str>)) -> io::Result<()> {
    let (id, game, name) = identity;
    // 失败与取消不持发布收据；成功必须从安装登记事务进入。
    let receipt = History { id, game, name, phase, total: result.0, error: result.1 };
    match phase {
        "failed" | "cancelled" => database::for_user()?.write_transaction(|tx| Ok(receipt.save(tx)?)).map_err(io::Error::other),
        _ => Err(io::Error::other("成功必须随游戏登记一起提交")),
    }
}
