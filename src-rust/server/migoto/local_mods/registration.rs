//! Mod 任务以活动登记为准，独立导入从工作区令牌确权而不访问外部正文。

use super::{BODY_CONFLICT, ModWorkspace, Protocol, ROOT, invalid, optional};
use crate::server::{
    database,
    filesystem::UserDirs,
    game_install::{imports, layout::TASK_DIRECTORY, manifest::component_key, registry},
    migoto::importers,
    task_cache,
};
use rusqlite::Connection;
use std::{fs::File, io, path::Path};

pub(super) fn workspace(target: (&str, &str), api: ModWorkspace) -> io::Result<File> {
    let data = UserDirs::current()?.data_dir();
    require_workspace(&data, target.0, api)?;
    registered_workspace(target, &data)?.ok_or_else(|| invalid("游戏任务已变化，请刷新 Mod 页面。"))
}

// 管理页、资源检查和导入只允许当前游戏实际支持的工作区。
pub(super) fn require_workspace(data: &Path, game: &str, api: ModWorkspace) -> io::Result<()> {
    if !importers(data)?.iter().any(|entry| {
        entry.game_id == game
            && entry.capabilities().iter().any(|cap| cap.mode.workspace() == api && cap.mode.protocol() != Protocol::Native)
    }) {
        return Err(invalid("游戏未登记所选 Mod 工作区。"));
    }
    Ok(())
}

pub(super) fn registered_workspace(target: (&str, &str), data: &Path) -> io::Result<Option<File>> {
    let config = UserDirs::current()?.open_config_root()?;
    let db = database::Database::open_read_only_in(&config).map_err(io::Error::other)?;
    let connection = db.read_connection().map_err(io::Error::other)?;
    registered_workspace_with(connection, (data, target))
}

pub(super) fn task_directory(data: &Path, id: &str) -> io::Result<File> {
    let games = task_cache::local_child(&task_cache::open_business_path(data)?, TASK_DIRECTORY.as_ref())?;
    task_cache::local_child(&games, id.as_ref())
}

pub(super) fn registered_workspace_with(connection: &Connection, (data, (game, task)): (&Path, (&str, &str))) -> io::Result<Option<File>> {
    let (directory, body) = if let Some(job) = registry::lookup(connection, game)?.filter(|job| job.job_id.to_string() == task) {
        // 命中受管代次后不再回退导入；缺少本地任务只能作为缺失报告。
        let Some(directory) = optional(task_directory(data, task))? else { return Ok(None) };
        // 同一任务句柄既用于核对收据，也用于之后访问 Mod，避免依赖正文、EXE 或 Prefix。
        registry::verified_receipt(&directory, &job)?;
        (directory, job.folder)
    } else {
        let binding = imports::lookup(connection, game)?.filter(|binding| !binding.associated() && binding.job_id.to_string() == task);
        let Some(binding) = binding else { return Ok(None) };
        // 独立任务只验本地令牌，不跟随外部正文的映射，即使原盘离线也可管理 Mod。
        (binding.workspace()?, binding.folder)
    };
    // 按游戏正文的 Windows 分量语义比较；已登记的同名正文不能用目录类型来判别。
    let folded;
    let body = if body.is_ascii() {
        &body
    } else {
        folded = component_key(&body);
        &folded
    };
    if body.eq_ignore_ascii_case(ROOT) {
        let issue = crate::UiIssue::new(BODY_CONFLICT, "已登记的游戏本体与 Mod 工作区重名，已停止此 Mod 操作。游戏文件未改动。");
        return Err(io::Error::new(io::ErrorKind::InvalidData, issue));
    }
    Ok(Some(directory))
}
