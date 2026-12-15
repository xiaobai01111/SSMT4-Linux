//! 桌面设置与启动门控共用活动导入器和用户配置。
//! 选项随导入器 ID 保留，安装任务仍按游戏 ID 读取。

pub(crate) mod artifacts;
mod capabilities;
mod catalog_image;
mod deploy;
mod deployment;
pub(crate) mod downloads;
pub(crate) mod dx11;
mod dx12_deployment;
mod endpoint;
mod gamebanana;
pub(crate) mod ini;
pub(crate) mod local_mods;
mod mod_files;
pub(crate) mod mod_sources;
mod nexus;
mod nxm;
mod options;
mod ownership;
pub(crate) mod packages;
pub(crate) mod registry;
pub(crate) mod remote_mods;
pub(crate) mod runtime_files;
mod sources;
#[cfg(test)]
mod tests;
pub(crate) mod tool_settings;
pub(crate) use tool_settings::valid_path as valid_tool_path;

use super::{
    database::{self, first_column},
    filesystem::UserDirs,
    metadata::personal::{self, Receipt, RowChange},
    resource_updater::game,
};
pub(crate) use registry::{BridgeStrategy, MigotoMode, Protocol};
// 两个站点的图片都按条目网页校验，不能沿用附件下载或密钥请求的授权范围。
use catalog_image::CatalogImage;
pub(crate) use deployment::Cleanup;
pub(crate) use dx12_deployment::load as deployed_dx12;
pub(crate) use options::Options;
use options::{Change, requested_change};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
#[cfg(test)]
pub(crate) use sources::catalog::tests::{catalog_fixture, sign_fixture};
use sources::importers;
pub(crate) use sources::{Importer, valid_renderer_argument, validate_sources};
use std::{
    ffi::OsString,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

// 在独立校验进程内解析完整注册表，包括引用的工作区和受保护组件。
pub(super) fn validate_runtime() -> io::Result<()> {
    registry::validate_runtime_declarations()?;
    Options::from_stored(None)?;
    tool_settings::validate_declarations()
}

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

// 全局开关只决定启动门控，不阻止编辑导入器选项。
fn enabled(db: &Connection) -> io::Result<bool> {
    db.query_row("SELECT enabled FROM migoto_global WHERE id=1", [], first_column).map_err(io::Error::other)
}

// 直启不读取部署或全局开关。资源重新绑定后不沿用上次游戏的启动参数。
pub(crate) fn renderer_argument(game: &str, mode: MigotoMode) -> io::Result<String> {
    let sources = importers(&UserDirs::current()?.data_dir())?;
    sources
        .iter()
        .find(|entry| entry.game_id == game)
        .and_then(|entry| entry.renderer_argument(mode))
        .map(String::from)
        .ok_or_else(|| invalid("当前资源没有登记所选 DX 版本的直启参数，请更新资源或在「Mod 功能管理」中将游戏 DX 版本改回自动。"))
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
    for_check((db, game_id), &data_dir()?)?.map(Some).ok_or_else(|| invalid("当前游戏没有已登记的 3DMigoto 导入器，请先同步资源。"))
}

/// 检查读取当前资源及已保存选项，不受开关控制，也不要求游戏已安装。
pub(crate) fn for_check((db, game_id): (&Connection, &str), data_dir: &Path) -> io::Result<Option<(Importer, Options)>> {
    let Some(importer) = importers(data_dir)?.into_iter().find(|source| source.game_id == game_id) else {
        return Ok(None);
    };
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
            let (_, receipt) = personal::change(db, RowChange::MigotoGlobal, || save_global(db, enabled))?;
            Ok(receipt)
        }
        Change::Importer { importer, settings } => save_importer(db, importers, (&importer, &settings)),
    }
}

fn save_global(db: &Connection, enabled: bool) -> io::Result<()> {
    let rows = db.execute("UPDATE migoto_global SET enabled=?1 WHERE id=1", [enabled]).map_err(io::Error::other)?;
    if rows != 1 {
        return Err(invalid("3DMigoto 全局开关登记缺失。"));
    }
    Ok(())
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
    // 目录和依赖都由当前模式的能力决定。
    capabilities: Vec<capabilities::Capability>,
    // 尚无游戏资源登记时仍保留导入器，供用户配置。
    #[serde(skip_serializing_if = "Option::is_none")]
    game_name: Option<String>,
    options: Options,
    // 未登记安装任务时不发送占位 ID。
    #[serde(skip_serializing_if = "Option::is_none")]
    task_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment: Option<deploy::Versions>,
    #[serde(skip_serializing_if = "Option::is_none")]
    deployment_mode: Option<MigotoMode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    dx12_deployments: Vec<MigotoMode>,
    // 过期部署仍可撤销，不能当作已经通过启动预检。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stale_deployments: Vec<MigotoMode>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    enabled: bool,
    data_dir: PathBuf,
    importers: Vec<ImporterStatus>,
    // 无活动导入器的旧任务只能查看和撤销，不参与导入器选择。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    retired_deployments: Vec<deployment::Retired>,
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
    let dx12_root = dx12_deployment::root(deployment_root.as_ref())?;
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
            // 更新清单不会自动移动或抹去旧部署。
            let (deployment, deployment_mode, stale) = deployment::status(deployment_root.as_ref(), task_id.as_deref(), &importer.id)?;
            let dx12_deployments = dx12_deployment::status(dx12_root.as_ref(), task_id.as_deref())?;
            // 此处仅投影协议和回执，不解析外部磁盘，也不发起下载。
            let capabilities = importer.capabilities();
            let mut stale_deployments = dx12_deployment::stale((&data_dir, task_id.as_deref()), &importer, &dx12_deployments);
            if stale && let Some(mode) = deployment_mode {
                stale_deployments.push(mode);
            }
            Ok(ImporterStatus {
                importer,
                capabilities,
                game_name,
                options: Options::from_stored(stored)?,
                task_id,
                deployment,
                deployment_mode,
                dx12_deployments,
                stale_deployments,
            })
        })
        .collect::<io::Result<Vec<_>>>()?;
    // 已经没有活动映射的任务单列，不能伪造可再次使用的导入器。
    let retired_deployments = deployment::retired(db, &importers, (deployment_root.as_ref(), dx12_root.as_ref()))?;
    Ok(Snapshot { enabled: enabled(db)?, data_dir, importers, retired_deployments })
}

fn settings(args: &[OsString], input: impl Read) -> io::Result<Snapshot> {
    // 非法操作不打开数据库，避免在检查载荷之前触发存储迁移。
    let change = requested_change(args, input)?;
    let turning_off = matches!(&change, Some(Change::Global { enabled: false }));
    if turning_off {
        UserDirs::current()?.open_data_dir()?;
    }
    let data_dir = UserDirs::current()?.data_dir();
    let importers = importers(&data_dir)?;
    let mut db = database::for_user()?;
    let connection = db.connection().map_err(io::Error::other)?;
    let behavior = if change.is_some() { TransactionBehavior::Immediate } else { TransactionBehavior::Deferred };
    let tx = connection.transaction_with_behavior(behavior).map_err(io::Error::other)?;
    // 先冻结旧开关的启动资格并取得租约，避免 Bridge 在关闭时才写入新部署。
    let cleanup = if turning_off { Some(Cleanup::plan(&tx, None)?) } else { None };
    // 写入与快照在同一事务中；无效的快照不会把新设置留在库里。
    let receipt = change.map(|change| save(&tx, &importers, change)).transpose()?;
    // 仍持有写锁，读取到的快照不会混入另一窗口刚保存的导入器选项。
    let mut snapshot = snapshot(&tx, data_dir, importers)?;
    snapshot.after_cleanup(cleanup.as_ref())?;
    // 文件已清理时，设置提交和可信回执必须都成功才能显示完成。
    let committed = tx.commit().map_err(io::Error::other).and_then(|()| receipt.map_or(Ok(()), Receipt::finish));
    Cleanup::after_prune(cleanup.as_ref(), committed)?;
    Ok(snapshot)
}

impl Snapshot {
    fn after_cleanup(&mut self, cleanup: Option<&Cleanup>) -> io::Result<()> {
        let Some(cleanup) = cleanup else { return Ok(()) };
        cleanup.prune()?;
        self.retired_deployments.clear();
        for importer in &mut self.importers {
            importer.deployment = None;
            importer.dx12_deployments.clear();
            importer.stale_deployments.clear();
        }
        Ok(())
    }
}

// 指令只允许一个动作，避免多余参数在不同入口产生不同解释。
fn single_action(args: &[OsString]) -> Option<&str> {
    let [arg] = args else { return None };
    arg.to_str()
}

/// 桌面助手只接收动作和受控标识符，不接收安装目录或网络地址。
pub fn ui_migoto(args: &[OsString], input: impl Read, out: impl Write) -> io::Result<()> {
    // Mod 生命周期与导入器设置使用同一个可信 IPC，但回执不混在设置快照里。
    let action = single_action(args);
    let state = match action {
        Some(action @ ("mods" | "remote-mods" | "mod-folder" | "inspect-mod-assets" | "open-mod-assets")) => {
            return mod_action(action, input, out);
        }
        Some(action @ ("local" | "releases")) => return packages::package_action(action, input, out),
        Some(action @ ("deploy" | "undeploy" | "undeploy-retired")) => deploy::change(action, input)?,
        _ => settings(args, input)?,
    };
    serde_json::to_writer(out, &state).map_err(io::Error::from)
}

fn mod_action(action: &str, input: impl Read, out: impl Write) -> io::Result<()> {
    match action {
        "mods" => local_mods::run(input, out),
        "mod-folder" => local_mods::folder::run(input, out),
        "inspect-mod-assets" | "open-mod-assets" => local_mods::assets::run(action == "open-mod-assets", input, out),
        _ => remote_mods::run(input, out),
    }
}
