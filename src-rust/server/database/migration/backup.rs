//! 迁移写锁固定备份代次；第二个只读连接通过 SQLite 备份 API 读入已提交的 WAL。

use super::{DatabaseError, DatabaseResult};
use crate::server::{
    filesystem::locations::backup_sqlite_snapshot,
    logging::{Event, Level},
};
use rusqlite::{Connection, OpenFlags};
use std::{
    fs::{File, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(super) fn before_upgrade(path: &Path) -> DatabaseResult<PathBuf> {
    // 用持锁写者自身执行 sqlite3_backup 会返回忙；先读另一个连接上的提交代次。
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let source = Connection::open_with_flags(path, flags)?;
    save(&source, path)
}

pub(in crate::server::database) fn save(source: &Connection, path: &Path) -> DatabaseResult<PathBuf> {
    let backup = save_private(source, path).map_err(|error| DatabaseError::new("创建迁移前备份失败；没有开始执行迁移", error))?;
    Event::new(Level::Info, ("database", "migration_backup"), "迁移前 SQLite 一致性备份已保存").record();
    Ok(backup)
}

fn save_private(source: &Connection, path: &Path) -> DatabaseResult<PathBuf> {
    // 备份随配置根存放，不使用可能位于不同卷的系统临时目录。
    let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let directory =
        tempfile::Builder::new().prefix("ssmt4-before-migration-").permissions(Permissions::from_mode(0o700)).tempdir_in(parent)?;
    let backup_name = crate::server::config::DATABASE_FILE;
    let file = directory.path().join(backup_name);
    // SQLite 负责读取页和日志，不能按主文件当前字节推测逻辑内容。
    backup_sqlite_snapshot(source, &file)?;
    // 先同步副本及其目录，才允许迁移修改原库。未完成的备份不会报告为可用。
    let written = File::open(file)?;
    written.set_permissions(Permissions::from_mode(0o600))?;
    written.sync_all()?;
    let contents = File::open(directory.path())?;
    contents.sync_all()?;
    let path = directory.keep().join(backup_name);
    // keep 之后的同步失败仍保留完成的副本；调用方不会启动升级。
    let parent = File::open(parent)?;
    parent.sync_all()?;
    Ok(path)
}
