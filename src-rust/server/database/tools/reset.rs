//! 在同一文件系统暂存新库，旧库直到备份同步后才离开活动路径。
//! 布局租约排除本应用的连接，SQLite 锁另行排除直接打开主库的读者。

use super::super::{Database, DatabaseError, DatabaseResult, migration};
use crate::server::{
    config::{DATABASE_FILE, first_database_sidecar},
    filesystem::descriptor,
};
use rustix::fs::{Mode, OFlags, RenameFlags, openat, renameat_with};
use std::{
    fs::{File, Permissions},
    io::{self, Write},
    os::unix::fs::PermissionsExt,
    path::Path,
};

pub(super) fn publish((config, directory): (&Path, &File), found: bool, mut out: impl Write) -> io::Result<()> {
    // 持有暂存目录直到原子替换完成，离开作用域后只清理空目录。
    let (_stage, staged) = stage_new(directory)?;

    let old = found.then(|| lock_old(directory)).transpose().map_err(io::Error::other)?;
    require_no_sidecars(directory, "当前数据库")?;
    // 备份路径先写回执，随后发布失败时仍能找到保存的副本。
    if let Some(db) = &old {
        let backup = db.read_connection().and_then(|connection| migration::backup(connection, directory)).map_err(io::Error::other)?;
        writeln!(out, "backup: {}", config.join(backup).display())?;
    }
    // 若备份或回执失败，此前只完成 SQLite 自身的日志结算，旧主库仍在活动位置。
    // 从未存在的主库不能覆盖其他 SQLite 进程刚建立的文件。
    let flags = if found { RenameFlags::empty() } else { RenameFlags::NOREPLACE };
    renameat_with(&staged, DATABASE_FILE, directory, DATABASE_FILE, flags)?;
    directory.sync_all().map_err(|error| stage_error("已替换旧库，但同步活动目录失败", error))?;
    // SQLite 锁不能先于文件提交释放，否则离线读者可能仍在操作旧库。
    if let Some(db) = old {
        db.shutdown().map_err(io::Error::other)?;
    }
    writeln!(out, "reset: ok")
}

fn stage_new(parent: &File) -> io::Result<(tempfile::TempDir, File)> {
    // 新库始终在同一卷上完成初始化，失败不打开旧库。
    let stage =
        tempfile::Builder::new().prefix(".ssmt4-db-reset-").permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(parent))?;
    let name = stage.path().file_name().expect("暂存目录名");
    let staged = File::from(openat(parent, name, OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW, Mode::empty())?);
    Database::open_user_at(&staged, true).and_then(Database::shutdown).map_err(io::Error::other)?;
    require_no_sidecars(&staged, "新建数据库")?;
    let new_file = File::open(descriptor(&staged).join(DATABASE_FILE)).map_err(|error| stage_error("打开新建数据库", error))?;
    // 文件离开私有暂存目录后仍不能扩大读取权限。
    new_file.set_permissions(Permissions::from_mode(0o600))?;
    new_file.sync_all()?;
    Ok((stage, staged))
}

fn lock_old(directory: &File) -> DatabaseResult<Database> {
    let database = Database::open_recovery_in(directory)?;
    let db = database.read_connection()?;
    let reset_error = |error| DatabaseError::new("无法独占开发数据库；请关闭其他 SQLite 连接后重试", error);
    let is_delete = |row: &rusqlite::Row<'_>| Ok(row.get_ref(0)? == rusqlite::types::ValueRef::Text(b"delete"));
    // 先用普通模式退出 WAL，让 SQLite 回收共享日志，再持独占锁跨越备份与文件替换。
    let delete = db.query_row("PRAGMA journal_mode = DELETE", [], is_delete).map_err(reset_error)?;
    db.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN EXCLUSIVE; COMMIT;").map_err(reset_error)?;
    // 独占前的间隙仍可能有外部连接切回 WAL，因此锁内再确认。
    let still_delete = db.query_row("PRAGMA journal_mode", [], is_delete).map_err(reset_error)?;
    if !delete || !still_delete {
        return Err(DatabaseError::new("重置开发数据库", "未能结束 SQLite 日志模式；请关闭其他 SQLite 连接后重试"));
    }
    Ok(database)
}

fn stage_error(operation: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{operation}：{error}"))
}

// 不手动删除日志；未能由 SQLite 清理时保留现场。
fn require_no_sidecars(directory: &File, role: &str) -> io::Result<()> {
    match first_database_sidecar(directory)? {
        None => Ok(()),
        Some(name) => Err(io::Error::other(format!("{role}仍有 SQLite 日志 {}，未替换旧库；请离线核对", name.to_string_lossy(),))),
    }
}
