//! SQLite 存放清单快照；旧快照只在确认数据库已有该类别的行后才从任务缓存解绑。

use super::{DAY, Kind, Snapshot, UserDirs, task_cache};
use crate::server::database::{Database, DatabaseResult};
use rusqlite::{
    OptionalExtension, params,
    types::{FromSql, FromSqlError, FromSqlResult, ValueRef},
};
use std::{fs::File, io};

const LEGACY_FILE: &str = "catalog.json";

pub(super) struct Stored {
    pub(super) snapshot: Snapshot,
    // 此时间只约束清单；源链接仍使用各自的获取时间和有效期。
    pub(super) expires_at: i64,
}

fn key(kind: Kind) -> &'static str {
    // 开发清单的离线版本与下载链接不能覆盖正式来源的历史归属。
    let (active, worktree) = match kind {
        Kind::Proton => ("catalog:proton", "worktree-catalog:proton"),
        Kind::Dxvk => ("catalog:dxvk", "worktree-catalog:dxvk"),
        Kind::Vkd3d => ("catalog:vkd3d", "worktree-catalog:vkd3d"),
    };
    if crate::development_resources().is_some() { worktree } else { active }
}

impl FromSql for Snapshot {
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        // 借用 SQLite 正文直接解码，不复制整个清单字符串。
        serde_json::from_str(value.as_str()?).map_err(|error| FromSqlError::Other(Box::new(error)))
    }
}

impl Stored {
    fn query_saved(db: &mut Database, kind: Kind) -> DatabaseResult<Option<Self>> {
        let saved = db
            .connection()?
            .query_row("SELECT value, expires_at FROM cache WHERE key = ?1", [key(kind)], |row| {
                let (snapshot, expires_at) = row.try_into()?;
                Ok(Self { snapshot, expires_at })
            })
            .optional()?;
        Ok(saved)
    }

    pub(super) fn load(db: &mut Database, kind: Kind) -> io::Result<Option<Self>> {
        let saved = Self::query_saved(db, kind).map_err(io::Error::other)?;
        // 首次桌面启动前也能用独立版本助手导入。
        // 锁内发现文件已被迁移时仍重读数据库。
        if saved.is_none()
            && let Some(parent) = legacy_root()?
        {
            migrate(db, &parent, kind)?;
            return Self::query_saved(db, kind).map_err(io::Error::other);
        }
        Ok(saved)
    }

    pub(super) fn upsert(&self, db: &mut Database, kind: Kind, replace: bool) -> DatabaseResult<()> {
        let value = serde_json::to_string(&self.snapshot).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        // 自动提交单条语句；刷新覆盖整行，升级不能覆盖另一进程已经保存的新行。
        let written = db.connection()?.execute(
            "INSERT INTO cache (key, value, expires_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value, expires_at = excluded.expires_at WHERE ?4",
            params![key(kind), value, self.expires_at, replace],
        );
        written.map(|_| ()).map_err(Into::into)
    }
}

fn legacy_child(parent: &File, name: &str) -> io::Result<Option<File>> {
    use io::ErrorKind::{NotADirectory, NotFound, PermissionDenied};
    match task_cache::local_child(parent, name.as_ref()) {
        Ok(dir) => Ok(Some(dir)),
        Err(error)
            if matches!(error.kind(), NotFound | NotADirectory | PermissionDenied)
                || matches!(error.raw_os_error(), Some(libc::ELOOP | libc::EXDEV)) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

fn legacy_root() -> io::Result<Option<File>> {
    if crate::development_resources().is_some() {
        return Ok(None);
    }
    let data = UserDirs::current()?.open_data_dir()?;
    // 旧目录不再承载业务状态，不创建它，也不经由链接或挂载别名寻找旧缓存。
    let Some(cache) = legacy_child(&data, "cache")? else {
        return Ok(None);
    };
    legacy_child(&cache, "catalog")
}

fn migrate(db: &mut Database, parent: &File, kind: Kind) -> io::Result<()> {
    let Some(directory) = legacy_child(parent, kind.directory())? else {
        return Ok(());
    };
    // 同类旧读写器共用此锁；
    // 异常或损坏的文件不导入、不删除，也不挡住新缓存。
    directory.lock()?;
    let Some(snapshot) = load_legacy(&directory)? else {
        return Ok(());
    };
    // 只沿用旧获取时间，升级动作本身不续期。
    let fetched_at =
        snapshot.catalog.as_ref().map(|entry| entry.fetched_at).or_else(|| snapshot.links.values().map(|entry| entry.fetched_at).max());
    let expires_at = fetched_at.map_or(0, |at| at.saturating_add(DAY));
    let saved = Stored { snapshot, expires_at };
    saved.upsert(db, kind, false).map_err(io::Error::other)?;
    // 写库失败仍留原件；提交后崩溃，下次启动也只会整理旧名，不会倒退缓存。
    task_cache::remove_at(&directory, LEGACY_FILE)
}

fn load_legacy(directory: &File) -> io::Result<Option<Snapshot>> {
    // 可重建的旧记录不值得阻塞读取；
    // 真实磁盘故障仍报告给调用方。
    match task_cache::load(directory, LEGACY_FILE.as_ref()) {
        Err(error) if unusable(&error) => Ok(None),
        result => result,
    }
}

fn unusable(error: &io::Error) -> bool {
    use io::ErrorKind::{InvalidData, Other, PermissionDenied, UnexpectedEof};
    // load 对非法文件类型或指向同一 inode 的多个名字使用自定义错误。
    error.raw_os_error().is_none() && matches!(error.kind(), InvalidData | Other | PermissionDenied | UnexpectedEof)
}

pub(in crate::server) fn migrate_catalogs(db: &mut Database) -> io::Result<()> {
    let Some(parent) = legacy_root()? else {
        return Ok(());
    };
    for kind in [Kind::Proton, Kind::Dxvk, Kind::Vkd3d] {
        migrate(db, &parent, kind)?;
    }
    Ok(())
}
