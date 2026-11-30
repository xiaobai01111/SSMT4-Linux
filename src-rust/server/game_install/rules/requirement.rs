//! 启动前置是安装配置，不是安装过程日志；与同一代登记一起读取和删除。
use super::{Installed, invalid, manifest};
use crate::server::{database, filesystem::UserDirs, game_install::installed_metadata::recovery, metadata, task_cache};
use rusqlite::params;
use std::{
    fs::File,
    io::{self, BufReader},
};

// 升级前的提示只能阻止离线直启，不授予执行权。没有来源身份的旧文件不按名字删除。
fn legacy(root: &File, row: &Installed) -> io::Result<Option<String>> {
    let Some(file) = task_cache::open_record(root, ".ssmt4-required.json".as_ref())? else {
        return Ok(None);
    };
    if file.metadata()?.len() > 10 * 1024 * 1024 {
        return Err(invalid("旧启动前置提示超过配置上限"));
    }
    let (plan, path): (String, String) = serde_json::from_reader(BufReader::new(file))?;
    if plan != row.plan_sha256 {
        return Ok(None);
    }
    manifest::validate_path(&path)?;
    Ok(Some(path))
}

const SAVE: &str = "UPDATE game_installations SET required_launcher=?1 WHERE job_id=?2 AND game_id=?3 AND plan_sha256=?4";

// 两种写者都必须同时匹配任务、游戏和计划，不以展示名称或复用的游戏 ID 覆盖新安装。
fn update_launcher(db: &rusqlite::Connection, row: &Installed, path: &str) -> rusqlite::Result<bool> {
    let fields = params![path, row.job_id, row.game_id, row.plan_sha256];
    let changed = db.execute(SAVE, fields)?;
    Ok(changed == 1)
}

pub(super) fn remember(row: &Installed, path: &str) -> io::Result<()> {
    manifest::validate_path(path)?;
    let mut db = database::for_user()?;
    // 只有已初始化固定库的安装才签发变更；旧库首次迁移不需要依赖新恢复目录。
    let data = metadata::initialized()?.then(|| UserDirs::current().map(|d| d.data_dir())).transpose()?;
    let key = recovery::key(&row.game_id, row.job_id);
    let change = db
        .write_transaction(|tx| {
            let before = data.as_ref().map(|data| recovery::value((data, tx), &row.game_id, None)).transpose()?.flatten();
            if !update_launcher(tx, row, path)? {
                return Err(invalid("启动前置所属的安装已变化").into());
            }
            let Some(data) = &data else {
                return Ok(None);
            };
            let after = recovery::value((data, tx), &row.game_id, None)?;
            Ok(metadata::prepare_change((recovery::KIND, &key), before.as_ref(), after.as_ref())?)
        })
        .map_err(io::Error::other)?;
    if let (Some(change), Some(data)) = (change, data) {
        // 先提交源事务再确认固定库，不可把失败回滚的启动要求标为当前可信值。
        let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
        let actual = recovery::value((&data, conn), &row.game_id, None).map_err(metadata::unprotected)?;
        metadata::finish(Some(change), actual.as_ref())?;
    }
    Ok(())
}

// 只在旧安装归档之前导入一次；新任务从冻结计划随成功登记提交，不另写提示文件。
pub(crate) fn migrate_requirement(root: &File, row: &Installed) -> io::Result<()> {
    if let Some(path) = legacy(root, row)? {
        // 转换旧格式不是用户保存，不为同一启动要求产生新的可信世代。
        let db = database::for_user()?;
        let conn = db.read_connection().map_err(io::Error::other)?;
        if !update_launcher(conn, row, &path).map_err(io::Error::other)? {
            return Err(invalid("旧启动前置所属的安装已变化"));
        }
    }
    Ok(())
}

pub(super) fn offline(root: &File, row: &Installed) -> io::Result<Option<String>> {
    let db = database::for_user()?;
    let sql = "SELECT required_launcher,EXISTS(SELECT 1 FROM game_installed_metadata WHERE job_id=?1)
        FROM game_installations WHERE job_id=?1 AND game_id=?2 AND plan_sha256=?3";
    let (path, archived): (Option<String>, bool) = db
        .read_connection()
        .map_err(io::Error::other)?
        .query_row(sql, params![row.job_id, row.game_id, row.plan_sha256], |r| r.try_into())
        .map_err(io::Error::other)?;
    // 即便升级后从未启动下载宿主，仍须尊重旧安装要求；已迁移则不再解析磁盘文件。
    if path.is_some() || archived { Ok(path) } else { legacy(root, row) }
}
