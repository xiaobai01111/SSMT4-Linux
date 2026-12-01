//! 成功登记与完成历史同事务提交。
//! 只接受完全相同的重放，从不覆盖另一安装或早先的终态。

use super::installed_metadata::recovery;
use super::manifest::Plan;
use super::prefix_launcher::PrefixLauncher;
use crate::server::{
    database::{self, Database, DatabaseResult},
    filesystem::UserDirs,
    metadata::{
        self, Delta,
        history::{DOWNLOAD, capture_key},
    },
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{io, path::Path};

mod maintenance;
pub(in crate::server::game_install) use maintenance::installation_completed;
pub(crate) use maintenance::{check_removal_relocation, verified_receipt, was_completed};
mod receipt;
pub(crate) use receipt::{Installed, Receipt};

pub(crate) fn database_floor(db: &Connection) -> io::Result<i64> {
    // 公共历史和不依赖缓存目录的活动任务占用同一编号空间。
    let sql = "SELECT max(ifnull((SELECT max(job_id) FROM install_history),0),
        ifnull((SELECT max(install_job) FROM managed_installations),0),
        ifnull((SELECT max(job_id) FROM game_installations),0),
        ifnull((SELECT max(job_id) FROM game_directory_imports),0),
        ifnull((SELECT max(job_id) FROM download_tasks),0),
        ifnull((SELECT max(job_id) FROM remote_mod_jobs),0))";
    let floor = db.query_row(sql, [], crate::server::database::first_column);
    floor.map_err(io::Error::other)
}

pub(crate) fn lookup(db: &Connection, game_id: &str) -> io::Result<Option<Installed>> {
    let sql = "SELECT game_id,job_id,folder,channel,quality,version,entry,plan_sha256 FROM game_installations WHERE game_id=?1";
    db.query_row(sql, [game_id], |row| {
        let (game_id, job_id, folder, channel, quality, version, entry, plan_sha256) = row.try_into()?;
        Ok(Installed { game_id, job_id, folder, channel, quality, version, entry, plan_sha256 })
    })
    .optional()
    .map_err(io::Error::other)
}

// 即使已经卸载或向导失败，容器日志仍属于当时的任务，并不随 Dock 或配置草稿变化。
pub(crate) fn last_job(db: &Connection, game: &str) -> io::Result<Option<i64>> {
    let sql = "SELECT max(job_id) FROM install_history WHERE kind='game' AND release_id=?1";
    let id = db.query_row(sql, [game], crate::server::database::first_column);
    id.map_err(io::Error::other)
}

// 所有终态共用一个只追加的任务索引；
// 与组件历史使用相同的分页顺序。
struct History<'a> {
    id: i64,
    game: &'a str,
    name: &'a str,
    phase: &'a str,
    total: Option<i64>,
    error: Option<&'a str>,
}

impl History<'_> {
    fn save(&self, db: &Connection) -> rusqlite::Result<()> {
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
    let (total, error) = result;
    // 失败与取消可不持发布收据；成功必须从安装登记事务进入。
    if !matches!(phase, "failed" | "cancelled") {
        return Err(io::Error::other("成功必须随游戏登记一起提交"));
    }
    let receipt = History { id, game, name, phase, total, error };
    let protect = metadata::initialized()?;
    let key = id.to_string();
    let mut db = database::for_user()?;
    // 终态触发器一并更新阶段、断点与可见索引；前后投影都在这次写事务内观察。
    let change = db
        .write_transaction(|tx| {
            let before = if protect { capture_key(tx, id)? } else { None };
            receipt.save(tx)?;
            if !protect {
                return Ok(None);
            }
            let after = capture_key(tx, id)?;
            Ok(metadata::prepare_change((DOWNLOAD, &key), before.as_ref(), after.as_ref())?)
        })
        .map_err(io::Error::other)?;
    if change.is_some() {
        // 只能以已提交记录确认归档，不把写入时的候选当成读回结果。
        let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
        let actual = capture_key(conn, id).map_err(metadata::unprotected)?;
        metadata::finish(change, actual.as_ref())?;
    }
    Ok(())
}

// 公开计划、正式清单和物理目录各有自己的证明；
// 不能用已存在的路径代替任何一项。
pub(crate) struct Binding<'a> {
    pub entry: &'a str,
    pub plan_sha: &'a str,
    pub integrity: Option<&'a str>,
    pub body: Option<[u8; 64]>,
}

// 调用方已经同步目录收据；事务失败后重试结算，不得再次运行或解包。
pub(crate) fn complete(id: i64, plan: &Plan, proof: Binding<'_>) -> io::Result<()> {
    // SQLite INTEGER 有符号；超过上界的大小不能静默截断后交给下载中心。
    let receipt = History {
        id,
        game: &plan.game_id,
        name: &plan.folder,
        phase: "complete",
        total: Some(i64::try_from(plan.total_size).map_err(io::Error::other)?),
        error: None,
    };
    let protect = metadata::initialized()?;
    // 有密钥的计划不入恢复库，但不影响游戏安装及其终态历史。
    // 没有本体证明的旧安装也只留历史，不能凭一个同名目录授权恢复。
    let private_plan = protect && recovery::secret_urls(plan).is_err();
    let data = (protect && !private_plan && proof.body.is_some()).then(|| UserDirs::current().map(|d| d.data_dir())).transpose()?;
    let publication = Publication { receipt, plan, proof, data: data.as_deref(), history_key: id.to_string() };
    let mut db = database::for_user()?;
    let staged = db.write_transaction(|tx| publication.stage(tx, protect)).map_err(io::Error::other)?;
    publication.confirm(&db, staged)
}

struct Publication<'a> {
    receipt: History<'a>,
    plan: &'a Plan,
    proof: Binding<'a>,
    data: Option<&'a Path>,
    history_key: String,
}

struct Staged {
    change: Option<String>,
    install_key: Option<String>,
}

impl Publication<'_> {
    fn register(&self, db: &Connection) -> rusqlite::Result<bool> {
        let plan = self.plan;
        let proof = &self.proof;
        let launcher = PrefixLauncher::serialize_for_channel(&plan.channel, plan.prefix_launcher.as_ref())
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        // JSON null 表示按验收收据启动；SQL NULL 的旧安装仍可读取资源中的前置设置。
        let route = if plan.install.prefix_entry().is_some() { Some("null") } else { launcher.as_deref() };
        let args = params![
            plan.game_id,
            self.receipt.id,
            plan.folder,
            plan.channel,
            plan.quality,
            plan.version,
            proof.entry,
            proof.plan_sha,
            proof.integrity,
            proof.body.as_ref().map(<[_; 64]>::as_slice),
            plan.required_launcher,
            route
        ];
        // 已结算但卸载的任务不能用陈旧计划重新登记；存在另一代次时不能覆盖。
        let insert = "INSERT INTO game_installations(game_id,job_id,folder,channel,quality,version,entry,plan_sha256,integrity_sha256,body_id,required_launcher,prefix_launcher)
            SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12 WHERE NOT EXISTS(SELECT 1 FROM install_history WHERE job_id=?2)
            ON CONFLICT(game_id) DO NOTHING";
        if db.execute(insert, args)? != 0 {
            return Ok(true);
        }
        // 重放必须是同一安装的冻结修订、目录身份和启动器证明。
        db.query_row(
            "SELECT 1 FROM game_installations WHERE game_id=?1 AND job_id=?2 AND folder=?3
            AND channel=?4 AND quality=?5 AND version=?6 AND entry=?7 AND plan_sha256=?8 AND integrity_sha256 IS ?9
            AND body_id IS ?10 AND required_launcher IS ?11",
            &args[..11],
            |_| Ok(false),
        )
    }

    fn stage(&self, db: &Connection, protect: bool) -> DatabaseResult<Staged> {
        let id = self.receipt.id;
        let before = protect.then(|| capture_key(db, id)).transpose()?.flatten();
        let inserted = self.register(db)?;
        self.receipt.save(db)?;
        if !protect {
            return Ok(Staged { change: None, install_key: None });
        }
        let after = capture_key(db, id)?;
        // 只有本次真实新增且已持有物理证据的登记可以推进可信头。
        let installed = self.data.filter(|_| inserted).map(|data| recovery::candidate(data, db, (self.plan, id))).transpose()?;
        // 两种投影共用一个待提交批次，历史不会单独认可未发布的登记。
        let terminal = Delta { kind: DOWNLOAD, key: &self.history_key, before: before.as_ref(), after: after.as_ref() };
        if let Some(item) = installed {
            let installation = Delta { kind: &item.kind, key: &item.key, before: None, after: Some(&item.value) };
            let change = metadata::prepare_batch(&[terminal, installation])?;
            return Ok(Staged { change, install_key: Some(item.key) });
        }
        let change = metadata::prepare_batch(&[terminal])?;
        Ok(Staged { change, install_key: None })
    }

    // 业务库已提交，回读失败只能报告未受保护，不能再调用发布者。
    fn confirm(&self, db: &Database, staged: Staged) -> io::Result<()> {
        if staged.change.is_none() {
            return Ok(());
        }
        // 此连接借自完成写入的业务库，恢复库不会反向取得安装锁。
        let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
        let terminal = capture_key(conn, self.receipt.id).map_err(metadata::unprotected)?;
        let observed = (DOWNLOAD, self.history_key.as_str(), terminal.as_ref());
        if let Some((key, data)) = staged.install_key.zip(self.data) {
            let installed = recovery::value((data, conn), &self.plan.game_id, Some(self.plan)).map_err(metadata::unprotected)?;
            return metadata::finish_batch(staged.change, &[observed, (recovery::KIND, &key, installed.as_ref())]);
        }
        metadata::finish_batch(staged.change, &[observed])
    }
}
