//! 成功登记与完成历史同事务提交。
//! 只接受完全相同的重放，从不覆盖另一安装或早先的终态。

use super::installed_metadata::recovery;
use super::manifest::Plan;
use super::prefix_launcher::PrefixLauncher;
use crate::server::{
    database::{self, Database, DatabaseResult},
    filesystem::UserDirs,
    metadata,
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{io, path::Path};

mod history;
use history::History;
pub(crate) use history::terminal;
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

// 公开计划、正式清单和物理目录各有自己的证明；
// 不能用已存在的路径代替任何一项。
pub(crate) struct Binding<'a> {
    pub entry: &'a str,
    pub plan_sha: &'a str,
    pub integrity: Option<&'a str>,
    pub body: Option<[u8; 64]>,
}

// 调用方已经同步目录收据；事务失败后重试结算，不得再次运行或解包。
pub(crate) fn complete((id, stages): (i64, &[crate::server::task_progress::Stage]), plan: &Plan, proof: Binding<'_>) -> io::Result<()> {
    let receipt = History::complete(id, plan, stages)?;
    // 带私密值的计划和没有本体证明的旧安装仍可提交业务回执。
    let data = (proof.body.is_some() && recovery::secret_urls(plan).is_ok() && metadata::initialized()?)
        .then(|| UserDirs::current().map(|d| d.data_dir()))
        .transpose()?;
    let publication = Publication { receipt, plan, proof, data: data.as_deref() };
    let mut db = database::for_user()?;
    let staged = db.write_transaction(|tx| publication.stage(tx)).map_err(io::Error::other)?;
    staged.map_or(Ok(()), |change| publication.confirm(&db, change))
}

struct Publication<'a> {
    receipt: History<'a>,
    plan: &'a Plan,
    proof: Binding<'a>,
    data: Option<&'a Path>,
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

    fn stage(&self, db: &Connection) -> DatabaseResult<Option<(String, &Path)>> {
        let inserted = self.register(db)?;
        self.receipt.save(db)?;
        // 仅保护已实际新增且具有已发布本体证据的登记。
        let Some(data) = self.data.filter(|_| inserted) else { return Ok(None) };
        let item = recovery::candidate(data, db, (self.plan, self.receipt.id))?;
        let change = metadata::prepare_change((&item.kind, &item.key), None, Some(&item.value))?;
        Ok(change.map(|id| (id, data)))
    }

    // 业务库已提交，回读失败只能报告未受保护，不能再调用发布者。
    fn confirm(&self, db: &Database, (id, data): (String, &Path)) -> io::Result<()> {
        let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
        let installed = recovery::value((data, conn), &self.plan.game_id, Some(self.plan)).map_err(metadata::unprotected)?;
        metadata::finish(Some(id), installed.as_ref())
    }
}
