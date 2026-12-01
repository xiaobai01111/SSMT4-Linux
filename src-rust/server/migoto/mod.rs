//! 桌面设置与启动门控共用活动导入器和用户配置。
//! 选项随导入器 ID 保留，安装任务仍按游戏 ID 读取。

mod catalog_image;
mod deploy;
mod deployment;
pub(crate) mod downloads;
mod gamebanana;
pub(crate) mod local_mods;
mod mod_files;
pub(crate) mod mod_sources;
mod nexus;
mod nxm;
mod options;
pub(crate) mod packages;
pub(crate) mod remote_mods;
mod sources;
#[cfg(test)]
mod tests;

use super::{
    database::{self, first_column},
    filesystem::UserDirs,
    metadata::personal::{self, Receipt, RowChange},
    resource_updater::game,
};
// 两个站点的图片都按条目网页校验，不能沿用附件下载或密钥请求的授权范围。
use catalog_image::CatalogImage;
pub(crate) use deployment::Cleanup;
pub(crate) use options::Options;
use options::{Change, requested_change};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
pub(crate) use sources::Importer;
use sources::importers;
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
};

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// 全局开关只决定启动门控，不阻止编辑导入器选项。
fn enabled(db: &Connection) -> io::Result<bool> {
    db.query_row("SELECT enabled FROM migoto_global WHERE id=1", [], first_column).map_err(io::Error::other)
}

/// 启动入口已借到活动数据库；这里不另开连接或切换布局。
pub(crate) fn for_game((db, game_id): (&Connection, &str)) -> io::Result<Option<(Importer, Options)>> {
    configured_game((db, game_id), || Ok(UserDirs::current()?.data_dir()))
}

fn configured_game(
    (db, game_id): (&Connection, &str),
    data_dir: impl FnOnce() -> io::Result<PathBuf>,
) -> io::Result<Option<(Importer, Options)>> {
    // 关闭时直接退出，不要求已同步资源或可用的数据目录。
    if !enabled(db)? {
        return Ok(None);
    }
    let importer = importers(&data_dir()?)?
        .into_iter()
        .find(|source| source.game_id == game_id)
        .ok_or_else(|| invalid("当前游戏没有已登记的 3DMigoto 导入器，请先同步资源。"))?;
    // 关联可以随资源同步改变，选项始终跟随稳定的导入器 ID。
    let stored = db
        .query_row("SELECT options FROM migoto_importer_options WHERE importer_id=?1", [&importer.id], first_column)
        .optional()
        .map_err(io::Error::other)?;
    Ok(Some((importer, Options::from_stored(stored)?)))
}

fn save(db: &Connection, importers: &[Importer], change: Change) -> io::Result<Receipt> {
    match change {
        Change::Global { enabled } => {
            let (_, receipt) = personal::change(db, RowChange::MigotoGlobal, || {
                let rows = db.execute("UPDATE migoto_global SET enabled=?1 WHERE id=1", [enabled]).map_err(io::Error::other)?;
                if rows != 1 {
                    return Err(invalid("3DMigoto 全局开关登记缺失。"));
                }
                Ok(())
            })?;
            Ok(receipt)
        }
        Change::Importer { importer, settings } => save_importer(db, importers, (&importer, &settings)),
    }
}

fn save_importer(db: &Connection, importers: &[Importer], (importer, settings): (&str, &Options)) -> io::Result<Receipt> {
    // 不为不在活动清单中的导入器创建或覆盖选项。
    // 即使旧记录仍在库里，只有重新登记之后才允许更新。
    if !importers.iter().any(|source| source.id == importer) {
        return Err(invalid("3DMigoto 导入器不在活动资源来源中。"));
    }
    let options = serde_json::to_string(settings)?;
    let sql = "INSERT INTO migoto_importer_options (importer_id, options) VALUES (?1, ?2)
               ON CONFLICT(importer_id) DO UPDATE SET options=excluded.options";
    let (_, receipt) = personal::change(db, RowChange::MigotoImporter(importer), || {
        let rows = db.execute(sql, params![importer, options]).map_err(io::Error::other)?;
        if rows != 1 {
            return Err(invalid("3DMigoto 导入器选项未写入。"));
        }
        Ok(())
    })?;
    Ok(receipt)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImporterStatus {
    #[serde(flatten)]
    importer: Importer,
    // 尚无游戏资源登记时仍保留导入器，供用户配置。
    #[serde(skip_serializing_if = "Option::is_none")]
    game_name: Option<String>,
    options: Options,
    // 未登记安装任务时不发送占位 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment: Option<deploy::Versions>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    enabled: bool,
    data_dir: PathBuf,
    importers: Vec<ImporterStatus>,
}

fn snapshot(db: &Connection, data_dir: PathBuf, importers: Vec<Importer>) -> io::Result<Snapshot> {
    let mut worktree_names = game::worktree_names()?;
    let active_names = worktree_names.is_none();
    // 任务号用十进制文本传到桌面，避免 JavaScript 数字精度损失。
    // 外部正文关联沿用原任务；独立导入的 Mod 工作区不依赖正文在线。
    let sql = "SELECT (SELECT options FROM migoto_importer_options WHERE importer_id=?1),
                      coalesce((SELECT CAST(job_id AS TEXT) FROM game_installations WHERE game_id=?2),
                          (SELECT CAST(job_id AS TEXT) FROM game_directory_imports
                           WHERE game_id=?2 AND workspace_token IS NOT NULL)),
                      (SELECT name FROM game_resources WHERE id=?2 AND ?3)";
    let mut rows = db.prepare(sql).map_err(io::Error::other)?;
    let deployment_root = deployment::status_root(&data_dir)?;
    let importers = importers
        .into_iter()
        .map(|importer| {
            let (stored, task_id, active_name) = rows
                .query_row(params![importer.id, importer.game_id, active_names], |row| {
                    let options = row.get(0)?;
                    let task = row.get::<_, Option<String>>(1)?;
                    let name = row.get(2)?;
                    Ok((options, task, name))
                })
                .map_err(io::Error::other)?;
            let game_name = match &mut worktree_names {
                Some(names) => names.remove(&importer.game_id),
                None => active_name,
            };
            let deployment = deployment::status(deployment_root.as_ref(), task_id.as_deref())?;
            Ok(ImporterStatus { importer, game_name, options: Options::from_stored(stored)?, task_id, deployment })
        })
        .collect::<io::Result<_>>()?;
    Ok(Snapshot { enabled: enabled(db)?, data_dir, importers })
}

fn settings(args: &[OsString], input: impl Read) -> io::Result<Snapshot> {
    // 非法操作不打开数据库，避免在检查载荷之前触发存储迁移。
    let change = requested_change(args, input)?;
    let data_dir = UserDirs::current()?.data_dir();
    let importers = importers(&data_dir)?;
    let mut db = database::for_user()?;
    let connection = db.connection().map_err(io::Error::other)?;
    let behavior = if change.is_some() { TransactionBehavior::Immediate } else { TransactionBehavior::Deferred };
    let tx = connection.transaction_with_behavior(behavior).map_err(io::Error::other)?;
    // 先冻结旧开关的启动资格并取得租约，避免 Bridge 在关闭时才写入新部署。
    let cleanup = matches!(&change, Some(Change::Global { enabled: false })).then(|| Cleanup::plan(&tx, None)).transpose()?;
    // 写入与快照在同一事务中；无效的快照不会把新设置留在库里。
    let receipt = change.map(|change| save(&tx, &importers, change)).transpose()?;
    // 仍持有写锁，读取到的快照不会混入另一窗口刚保存的导入器选项。
    let mut snapshot = snapshot(&tx, data_dir, importers)?;
    if let Some(cleanup) = &cleanup {
        cleanup.prune()?;
        for importer in &mut snapshot.importers {
            importer.deployment = None;
        }
    }
    // 只有提交成功才写 stdout，未保存的改动不能成为成功回执。
    let committed = tx.commit();
    committed.map_err(io::Error::other)?;
    // 数据库已发布；若恢复回执失败，不能再执行同一次清理或写入。
    if let Some(receipt) = receipt {
        receipt.finish()?;
    }
    Ok(snapshot)
}

/// 桌面助手只接收动作和受控标识符，不接收安装目录或网络地址。
pub fn ui_migoto(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    // Mod 生命周期与导入器设置使用同一个可信 IPC，但回执不混在设置快照里。
    let action = match args {
        [arg] => arg.to_str(),
        _ => None,
    };
    let state = match action {
        Some(action @ ("mods" | "remote-mods" | "mod-folder")) => return mod_action(action, input, out),
        Some(action @ ("local" | "releases")) => return packages::package_action(action, input, out),
        Some(action @ ("deploy" | "undeploy")) => deploy::change(action, input)?,
        _ => settings(args, input)?,
    };
    serde_json::to_writer(out, &state).map_err(io::Error::from)
}

fn mod_action(action: &str, input: impl Read, out: impl Write) -> io::Result<()> {
    match action {
        "mods" => local_mods::run(input, out),
        "mod-folder" => local_mods::folder::run(input, out),
        _ => remote_mods::run(input, out),
    }
}
