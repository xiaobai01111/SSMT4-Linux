//! 迁移写锁固定备份代次；第二个只读连接通过 SQLite 备份 API 读入已提交的 WAL。

use super::super::{connection, pinned::Directory};
use super::{DatabaseError, DatabaseResult, equivalence, retention};
use crate::server::{
    config::DATABASE_FILE,
    filesystem::{FileMark, descriptor, leaf_mark},
    logging::{Event, Level},
};
use rusqlite::{
    Connection, OpenFlags,
    backup::{Backup, StepResult},
    ffi,
};
use rustix::fs::{Mode, OFlags, RenameFlags, openat, renameat_with};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Automatic,
    Protected,
}

pub(in crate::server::database) fn before_upgrade(directory: &Directory, name: &OsStr, expected: &Connection) -> DatabaseResult<PathBuf> {
    // 用持锁写者自身执行 sqlite3_backup 会返回忙；另开读连接借同一目录读已提交代次。
    let source = connection::open_reader(directory, name, false)?;
    let origin = if name == DATABASE_FILE { Origin::Automatic } else { Origin::Protected };
    BackupPlan::new(expected, directory.file(), origin).save_verified(|contents| write_candidate(&source, contents))
}

#[cfg(ssmt4_database_dev)]
pub(in crate::server::database) fn save(source: &Connection, parent: &File) -> DatabaseResult<PathBuf> {
    // dev-reset 的旧结构可能不属于当前清单；同样必须能从副本读回被替换的原始数据。
    BackupPlan::new(source, parent, Origin::Protected).save_verified(|contents| write_candidate(source, contents))
}

pub(super) struct BackupPlan<'a> {
    expected: &'a Connection,
    parent: &'a File,
    origin: Origin,
}

impl<'a> BackupPlan<'a> {
    pub(super) fn new(expected: &'a Connection, parent: &'a File, origin: Origin) -> Self {
        Self { expected, parent, origin }
    }

    pub(super) fn save_verified(&self, write: impl FnOnce(&File) -> DatabaseResult<()>) -> DatabaseResult<PathBuf> {
        let backup = self.save_private(write).map_err(backup_error)?;
        if self.origin == Origin::Automatic {
            // 完成发布和同步后才允许以新点为依据轮替旧点。
            let name = backup.parent().expect("备份在独立目录内").as_os_str();
            retention::rotate(self.parent, (name, self.expected), retention::MAX_BYTES).map_err(backup_error)?;
        }
        Event::new(Level::Info, ("database", "migration_backup"), "迁移前备份已经独立核验并保存").record();
        Ok(backup)
    }

    pub(super) fn save_private(&self, write: impl FnOnce(&File) -> DatabaseResult<()>) -> DatabaseResult<PathBuf> {
        // 备份随配置根存放；SQLite 的目的库也直接使用私有暂存目录的描述符。
        let parent = self.parent;
        let prefix = if self.origin == Origin::Automatic { retention::STAGING_PREFIX } else { ".ssmt4-before-migration-" };
        let directory = tempfile::Builder::new()
            .prefix(prefix)
            .rand_bytes(16)
            .permissions(Permissions::from_mode(0o700))
            .tempdir_in(descriptor(parent))?;
        let leaf = directory.path().file_name().and_then(OsStr::to_str).expect("ASCII 备份目录名");
        let published = &leaf[1..];
        let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let contents = File::from(openat(parent, leaf, flags, Mode::empty()).map_err(std::io::Error::from)?);
        let held = FileMark::capture(&contents)?.identity;
        let result = write(&contents).and_then(|()| self.verify_staged(&contents, published));
        // 写入或核验失败也先查目录身份，不能让 TempDir 清理替代目录。
        if !matches!(leaf_mark(parent, leaf.as_ref()), Ok(Some(mark)) if mark.identity == held) {
            drop(directory.keep());
            return Err(DatabaseError::new("保存备份", "暂存目录身份无法确认"));
        }
        result?;
        // 中断前未核验的目录没有正式备份名。发布不能覆盖任何旧恢复点。
        renameat_with(parent, leaf, parent, published, RenameFlags::NOREPLACE).map_err(std::io::Error::from)?;
        let path = PathBuf::from(published).join(DATABASE_FILE);
        drop(directory.keep());
        // 目录项落盘后才向上层返回成功；已发布点不再由暂存目录析构处理。
        parent.sync_all()?;
        Ok(path)
    }

    fn verify_staged(&self, contents: &File, published: &str) -> DatabaseResult<()> {
        let mark = verify_candidate(self.expected, contents).map_err(|error| DatabaseError::new("迁移前备份未通过核验", error))?;
        if self.origin == Origin::Automatic {
            // 凭证与副本一起发布；手动备份不能成为自动轮替的删除对象。
            retention::record(self.parent, (contents, published), mark)?;
        }
        Ok(())
    }
}

fn backup_error(error: DatabaseError) -> DatabaseError {
    DatabaseError::new("未能保存可用的迁移前备份；未更改原库", error)
}

pub(super) fn verify_candidate(source: &Connection, contents: &File) -> DatabaseResult<FileMark> {
    // 只读核验不触碰共享索引；核验结束后再次确认文件未被替换。
    let name = OsStr::new(DATABASE_FILE);
    let before = leaf_mark(contents, name)?
        .filter(|mark| !mark.directory && mark.ordinary_leaf())
        .ok_or_else(|| DatabaseError::new("打开备份", "无法确认独立的数据库文件"))?;
    let anchor = Directory::pin(contents)?;
    let mut candidate = connection::open_reader(&anchor, name, true)?;
    let tx = candidate.transaction()?;
    // 比对的所有候选行来自同一读事务，不能边读边接受其它连接提交的状态。
    equivalence::verify(source, &tx)?;
    let rollback = tx.rollback();
    rollback?;
    connection::close_file(candidate)?;
    if leaf_mark(contents, name)?.as_ref() != Some(&before) {
        return Err(DatabaseError::new("保存备份", "核验期间数据库文件已改变"));
    }
    Ok(before)
}

pub(super) fn write_candidate(source: &Connection, contents: &File) -> DatabaseResult<()> {
    let anchor = Directory::pin(contents)?;
    let reserve = OFlags::CREATE | OFlags::EXCL | OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    // 在 SQLite 打开之前独占保留名称，权限由已打开的描述符设置。
    let written = File::from(openat(contents, DATABASE_FILE, reserve, Mode::RUSR | Mode::WUSR).map_err(std::io::Error::from)?);
    written.set_permissions(Permissions::from_mode(0o600))?;
    let target = copied(source, &anchor, DATABASE_FILE.as_ref())?;
    // 副本必须能独立只读打开，不依赖 WAL 或为校验新建共享日志。原库的日志模式不变。
    let standalone =
        target.query_row("PRAGMA journal_mode=DELETE", [], |row| Ok(row.get_ref(0)? == rusqlite::types::ValueRef::Text(b"delete")))?;
    if !standalone {
        return Err(DatabaseError::new("创建迁移前备份", "未能生成独立数据库文件"));
    }
    // 先关闭 SQLite，再同步它写好的主文件与目录。
    connection::close_file(target)?;
    written.sync_all()?;
    contents.sync_all()?;
    Ok(())
}

pub(in crate::server) fn backup_snapshot_in(source: &Connection, directory: &File, name: &OsStr) -> DatabaseResult<()> {
    let anchor = Directory::pin(directory)?;
    connection::close_file(copied(source, &anchor, name)?)
}

fn copied(source: &Connection, anchor: &Directory, name: &OsStr) -> DatabaseResult<Connection> {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE;
    let mut target = anchor.open_vfs(name, flags, false)?;
    copy_snapshot(source, &mut target)?;
    Ok(target)
}

fn copy_snapshot(source: &Connection, target: &mut Connection) -> rusqlite::Result<()> {
    let backup = Backup::new(source, target)?;
    // 批次可继续读取，同一代次遇到忙锁则失败，不以不完整备份继续迁移。
    let code = loop {
        match backup.step(100)? {
            StepResult::Done => return Ok(()),
            StepResult::More => continue,
            StepResult::Busy => break ffi::SQLITE_BUSY,
            StepResult::Locked => break ffi::SQLITE_LOCKED,
            _ => break ffi::SQLITE_ERROR,
        }
    };
    Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))
}

#[cfg(test)]
pub(super) fn test_backup(path: &std::path::Path, expected: &Connection) -> DatabaseResult<PathBuf> {
    let parent = File::open(path.parent().expect("文件迁移夹具有父目录"))?;
    let anchor = Directory::pin(&parent)?;
    before_upgrade(&anchor, path.file_name().expect("文件迁移夹具有名称"), expected)
}
