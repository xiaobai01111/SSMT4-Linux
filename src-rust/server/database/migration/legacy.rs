//! 重构前的 launcher 系列只可显式重建；绝不进入正常迁移清单。

#[cfg(test)]
mod tests;
mod transfer;

use super::{DatabaseError, DatabaseResult, catalog, finish, guarded, run_scripts, snapshot};
use crate::server::{
    database::{connection, first_column, pinned::Directory},
    filesystem::descriptor,
};
use refinery_core::Migration;
use rusqlite::{Connection, OptionalExtension, Row, config::DbConfig, types::ValueRef};
use std::{ffi::OsStr, fs, fs::File, io, os::unix::fs::PermissionsExt, path::Path};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

// 文件保留 6311800 的字节；不能用后来同名、同版本的脚本重建这份证据。
const FILES: [(&str, &str); 4] = [
    ("V1__launcher.sql", include_str!("../../../databases/legacy/launcher/V1__launcher.sql")),
    ("V2__onboarding.sql", include_str!("../../../databases/legacy/launcher/V2__onboarding.sql")),
    ("V3__game_prefix_launcher.sql", include_str!("../../../databases/legacy/launcher/V3__game_prefix_launcher.sql")),
    ("V4__launcher_installer_jobs.sql", include_str!("../../../databases/legacy/launcher/V4__launcher_installer_jobs.sql")),
];

fn migrations(version: usize) -> DatabaseResult<Vec<Migration>> {
    FILES[..version].iter().map(|(name, sql)| catalog::from_file(name, sql)).collect()
}

fn in_snapshot<T>(db: &Connection, read: impl FnOnce(&Connection) -> DatabaseResult<T>) -> DatabaseResult<T> {
    // 发布预检可能已取得写锁；借用已有快照，不替调用者结束事务。
    if !db.is_autocommit() {
        return read(db);
    }
    // 直接调用时也不能让版本、数据和未完成任务各读到不同的 WAL 提交。
    let tx = db.unchecked_transaction()?;
    let result = read(&tx)?;
    tx.finish()?;
    Ok(result)
}

fn history_matches(db: &Connection, expected: &[Migration]) -> DatabaseResult<bool> {
    // 逐条比对有序前缀，而不只核对最后一条；缺行和多行都不是旧版。
    let mut statement = db.prepare("SELECT version,name,applied_on,checksum FROM main.refinery_schema_history ORDER BY version")?;
    let mut rows = statement.query([])?;
    for migration in expected {
        let Some(row) = rows.next()? else { return Ok(false) };
        if !matches_record(row, migration)? {
            return Ok(false);
        }
    }
    Ok(rows.next()?.is_none())
}

fn matches_record(row: &Row<'_>, migration: &Migration) -> DatabaseResult<bool> {
    // 摘要是 Refinery 的十进制原文；不能把非标准编码解析成同一个数字。
    let digest = migration.checksum().to_string();
    let key = (row.get_ref(0)?, row.get_ref(1)?, row.get_ref(3)?);
    let expected =
        (ValueRef::Integer(i64::from(migration.version())), ValueRef::Text(migration.name().as_bytes()), ValueRef::Text(digest.as_bytes()));
    let Ok(date) = row.get_ref(2)?.as_str() else { return Ok(false) };
    Ok(key == expected && OffsetDateTime::parse(date, &Rfc3339).is_ok())
}

fn same_history_table(db: &Connection, reference: &Connection) -> DatabaseResult<bool> {
    // 先核对普通表原定义，再读历史；同名视图不能投影伪造记录。
    let ddl = "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name='refinery_schema_history'";
    let actual = db.query_row(ddl, [], first_column::<String>).optional()?;
    let expected: String = reference.query_row(ddl, [], first_column)?;
    Ok(actual.as_deref() == Some(expected.as_str()))
}

fn known_prefix(db: &Connection) -> DatabaseResult<Option<usize>> {
    let head: i32 = db.pragma_query_value(None, "user_version", first_column)?;
    let version = head as usize;
    if !(1..=FILES.len()).contains(&version) || !catalog::active()?.matches_environment(db)? {
        return Ok(None);
    }
    let expected = migrations(version)?;
    let reference = snapshot::reference(&expected)?;
    if !same_history_table(db, &reference)? || !history_matches(db, &expected)? {
        return Ok(None);
    }
    // 仅有正确的历史不证明触发器、约束和数据仍是对应版本。
    if snapshot::schema(db)? != snapshot::schema(&reference)? {
        return Ok(None);
    }
    snapshot::integrity(db)?;
    Ok(Some(version))
}

/// 只承认证据完备的旧 launcher 前缀；识别不等于允许丢弃未结任务。
pub(in crate::server) fn pre_refactor(db: &Connection) -> DatabaseResult<bool> {
    in_snapshot(db, |db| Ok(known_prefix(db)?.is_some()))
}

#[cfg(test)]
fn stage_pre_refactor(source: &Connection, path: &Path) -> DatabaseResult<()> {
    let parent = File::open(path.parent().expect("旧库测试候选有父目录"))?;
    stage_pre_refactor_in(source, &parent, path.file_name().expect("旧库测试候选有文件名"))
}

/// 只向调用方的同卷私有工作区写入全新候选，绝不打开原库执行写操作。
pub(in crate::server) fn stage_pre_refactor_in(source: &Connection, parent: &File, name: &OsStr) -> DatabaseResult<()> {
    if Path::new(name).file_name() != Some(name) {
        return Err(DatabaseError::new("不能暂存重建业务库", "候选必须是单个文件名"));
    }
    let path = descriptor(parent).join(name);
    require_unused(&path)?;
    let new = in_snapshot(source, |source| build_candidate(source, parent))?;
    // SQLite 退出后同步主文件，最后以不覆盖的方式交给发布方。
    new.as_file().sync_all()?;
    new.persist_noclobber(&path).map_err(|error| DatabaseError::at_file("保存全新业务库候选失败", &path, error.error))?;
    Ok(())
}

fn require_unused(path: &Path) -> DatabaseResult<()> {
    // 主文件及伴随日志都必须没有占用，SQLite 才能独立打开本次候选。
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        // 不跟随链接；即使目标链接悬空，也不能认作未分配的候选路径。
        match fs::symlink_metadata(name) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
            Ok(_) => return Err(DatabaseError::new("不能暂存重建业务库", "候选路径或 SQLite 伴随文件已存在")),
        }
    }
    Ok(())
}

fn build_candidate(source: &Connection, parent: &File) -> DatabaseResult<tempfile::NamedTempFile> {
    let version = known_prefix(source)?
        .ok_or_else(|| DatabaseError::new("不能从元数据重建业务库", "原库不是与当前环境匹配的已知重构前 launcher 格式"))?;
    transfer::reject_pending(source, version)?;
    // 原设置可能含凭据；只在私有同卷文件内组装，失败由临时句柄回收。
    let new = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o600)).tempfile_in(descriptor(parent))?;
    let anchor = Directory::pin(parent)?;
    let name = new.path().file_name().expect("候选暂存文件名");
    let mut target = connection::open_configured(&anchor, name, connection::WriteMode::NoWait)?;
    let mode: String = target.query_row("PRAGMA main.journal_mode=DELETE", [], first_column)?;
    if mode != "delete" {
        return Err(DatabaseError::new("不能暂存重建业务库", "候选库必须能脱离伴随日志打开"));
    }
    let catalog = catalog::active()?;
    // 当前清单负责建库和收尾；旧库的原历史不转写到候选的 Refinery 历史。
    guarded(
        &mut target,
        |tx| {
            run_scripts(tx, catalog.fresh())?;
            // 只在迁出已结算回执时关闭触发器；后续的新任务仍正常处理。
            let trigger = DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER;
            tx.set_db_config(trigger, false)?;
            transfer::carry(source, tx, version)?;
            tx.set_db_config(trigger, true)?;
            Ok(())
        },
        |tx, _| finish(tx, catalog, true),
    )?;
    connection::close_file(target)?;
    Ok(new)
}
