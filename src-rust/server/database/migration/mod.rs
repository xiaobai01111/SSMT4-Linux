//! 独占写事务覆盖版本选择、备份、Refinery 执行与提交前核验。

mod backup;
mod catalog;
mod equivalence;
mod history;
mod legacy;
mod retention;
mod snapshot;

use super::{DatabaseError, DatabaseResult, guarded};
use crate::server::logging::{Event, Level};
#[cfg(ssmt4_database_dev)]
pub(super) use catalog::require_development_marker;
use catalog::{Catalog, State};
pub(in crate::server) use legacy::{pre_refactor, stage_pre_refactor_in};
use refinery_core::{Report, Runner};
use rusqlite::{Connection, Transaction};
use std::{
    io::Write,
    path::{Path, PathBuf},
};

pub(in crate::server) use backup::backup_snapshot_in;
pub(super) use backup::before_upgrade;

// 此导出只供开发重置使用；正式构建仅能在升级写锁下调用备份。
#[cfg(ssmt4_database_dev)]
pub(super) use backup::save as backup;

// 读取实际编号，不用清单长度推断版本，也不把应用发行号当作库版本。
pub(in crate::server) fn current_version() -> usize {
    catalog::current_version()
}

// 损坏库中的可读表只有匹配发布定义时才能参与恢复。
pub(in crate::server) fn known_table(db: &Connection, version: usize, name: &str) -> DatabaseResult<bool> {
    let version = i32::try_from(version).map_err(|error| DatabaseError::new("数据库版本无效", error))?;
    catalog::active()?.known_table(db, version, name)
}

/// 新开的只读连接使用同一快照核对历史和所需表；仅未建库时允许回退。
pub(in crate::server) fn initialized_table(db: &Connection, table: &str) -> DatabaseResult<bool> {
    let catalog = catalog::active()?;
    let tx = db.unchecked_transaction()?;
    let version = catalog.inspect(&tx)?.version();
    if version != 0 && !catalog.known_table(&tx, version, table)? {
        return Err(DatabaseError::new("数据库结构不兼容", format!("业务表 {table} 缺失或定义不符")));
    }
    tx.finish()?;
    Ok(version != 0)
}

// 恢复模块可以先核对历史，再单独检查未损坏的表。
/// 已有读事务可核对一致快照；不会补建历史或修改原库。
pub(in crate::server) fn verify_history(db: &Connection) -> DatabaseResult<usize> {
    let state = catalog::active()?.inspect(db)?;
    Ok(require_version(&state)? as usize)
}

// 调用者持有一致读事务，因此结构和完整性对应同一份历史。
pub(in crate::server) fn verify_snapshot(db: &Connection) -> DatabaseResult<usize> {
    let catalog = catalog::active()?;
    let version = require_version(&catalog.inspect(db)?)?;
    catalog.verify(db, version)?;
    Ok(version as usize)
}

fn require_version(state: &State<'_>) -> DatabaseResult<i32> {
    let version = state.version();
    if version == 0 {
        return Err(DatabaseError::new("数据库尚未初始化", "请先执行 db migrate 或启动应用"));
    }
    Ok(version)
}

// 诊断空库显示 V0，而历史无法识别时直接返回原始错误。
pub(super) fn status(db: Option<&Connection>, mut out: impl Write) -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let state = match db {
        Some(db) => catalog.inspect(db)?,
        None => State { runner: catalog.fresh(), applied: 0 },
    };
    writeln!(out, "{}", description(catalog, &state))?;
    for migration in state.pending() {
        writeln!(out, "{migration}")?;
    }
    Ok(())
}

// CLI 和日志共用计划摘要，不把用户名和目录放进通用事件。
fn description(catalog: &Catalog, state: &State<'_>) -> String {
    format!(
        "{}数据库：当前 V{}，目标 V{}，建库基线 V{}，最低支持 V{}，待执行 {} 项",
        catalog.mode,
        state.version(),
        catalog.target,
        catalog.baseline,
        catalog.minimum,
        state.pending().len()
    )
}

type MakeBackup<'a> = dyn Fn(&Connection) -> DatabaseResult<PathBuf> + 'a;

pub(super) fn apply(db: &mut Connection, backup: &MakeBackup<'_>, first: bool) -> DatabaseResult<()> {
    apply_with_backup(db, catalog::active()?, (Some(backup), first))
}

// 迁移夹具通常使用内存库；文件夹具只在真正升级时打开备份目录。
#[cfg(test)]
fn apply_catalog(db: &mut Connection, catalog: &Catalog, (path, first): (Option<&Path>, bool)) -> DatabaseResult<()> {
    let backup = |expected: &Connection| backup::test_backup(path.expect("文件迁移夹具必须提供路径"), expected);
    apply_with_backup(db, catalog, (path.map(|_| &backup as &MakeBackup<'_>), first))
}

fn apply_with_backup(db: &mut Connection, catalog: &Catalog, (backup, first): (Option<&MakeBackup<'_>>, bool)) -> DatabaseResult<()> {
    let mut saved = None;
    // SQLite 先取得写锁；只读备份和版本确认之间不会出现其他提交。
    let outcome = guarded(
        db,
        |tx| {
            let Some((runner, point)) = prepare_upgrade(tx, catalog, (backup, first))? else {
                return Ok(false);
            };
            saved = point;
            run_scripts(tx, runner)?;
            Ok(true)
        },
        |tx, changed| finish(tx, catalog, *changed),
    );
    if outcome.map_err(|error| failed(error, saved.as_deref()))? {
        // 仅在外层提交成功后通知用户，不能把脚本执行成功当作升级完成。
        Event::new(Level::Info, ("database", "migration_committed"), "结构、完整性及外键校验通过；迁移已提交").record();
    }
    Ok(())
}

fn prepare_upgrade<'a>(
    tx: &Transaction<'_>,
    catalog: &'a Catalog,
    (backup, first): (Option<&MakeBackup<'_>>, bool),
) -> DatabaseResult<Option<(&'a Runner, Option<PathBuf>)>> {
    let state = inspect_before_migration(catalog, tx, first)?;
    log_plan(catalog, &state);
    // 业务助手可能反复打开当前库；完整检查由启动核对和 db verify 执行。
    if state.pending().is_empty() {
        return Ok(None);
    }
    let version = state.version();
    if version == 0 {
        // 新库没有已发布版本可供备份。
        return Ok(Some((state.runner, None)));
    }
    catalog.verify(tx, version)?;
    let saved = backup.map(|save| save(tx)).transpose()?;
    Ok(Some((state.runner, saved)))
}

fn inspect_before_migration<'a>(catalog: &'a Catalog, tx: &Transaction<'_>, first: bool) -> DatabaseResult<State<'a>> {
    let state = catalog.inspect(tx)?;
    if !first {
        // 有文件名不代表曾发布正式结构，不能接管同名空库。
        require_version(&state)?;
    }
    Ok(state)
}

// 回调阶段不得写版本头，由事务收尾统一发布。
fn finish(tx: &Transaction<'_>, catalog: &Catalog, migrated: bool) -> DatabaseResult<()> {
    if migrated {
        // 连同历史一起提交；核对失败时两份版本信息均回滚。
        tx.pragma_update(None, "user_version", catalog.target)?;
        require_version(&catalog.inspect(tx)?)?;
        catalog.verify(tx, catalog.target)?;
    }
    catalog.label_development(tx)
}

// 无变更的业务连接不是一次升级，不用 Info 级别反复输出。
fn log_plan(catalog: &Catalog, state: &State<'_>) {
    let level = if state.pending().is_empty() { Level::Debug } else { Level::Info };
    Event::new(level, ("database", "migration_plan"), &description(catalog, state)).record();
}

fn failed(error: DatabaseError, backup: Option<&Path>) -> DatabaseError {
    let Some(directory) = backup.and_then(Path::parent).and_then(Path::file_name) else {
        return error;
    };
    // 回执只显示配置目录内的名称，不暴露用户路径；绝不在出错后自动还原。
    DatabaseError::new(format!("迁移失败；原库保留，备份在 {}，请退出所有实例后核对再恢复", directory.to_string_lossy()), error)
}

fn run_scripts(tx: &Transaction<'_>, runner: &Runner) -> DatabaseResult<Report> {
    runner.run(&mut history::Session(tx)).map_err(|error| DatabaseError::new("执行版本迁移", error))
}

#[cfg(test)]
mod tests;
