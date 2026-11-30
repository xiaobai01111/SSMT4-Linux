//! 盘点借活动配置库读取业务证明。不初始化数据库，也不在目录离线时运行迁移。

use super::Inventory;
use crate::server::{
    config::DATABASE_FILE,
    filesystem::{UserDirs, open_existing},
    task_cache,
};
use rusqlite::{Connection, OpenFlags};
use std::{io, os::unix::fs::MetadataExt, path::Path};

impl Inventory {
    pub(crate) fn database(&self) -> Option<&Connection> {
        self.catalog.as_ref()
    }

    pub(crate) fn database_error(&self) -> io::Error {
        io::Error::other(self.catalog_issue.as_deref().unwrap_or("业务数据库不可用").to_owned())
    }

    #[cfg(test)]
    pub(crate) fn with_database(db: Connection) -> Self {
        Self { catalog: Some(db), ..Self::default() }
    }

    pub(super) fn open_catalog(&mut self, data: &Path) {
        // 普通下载不依赖安装库。仅需要数据库凭据的来源把故障计入自己的扫描结果。
        match catalog(data) {
            Ok(db) => self.catalog = Some(db),
            Err(error) => self.catalog_issue = Some(format!("无法读取活动业务数据库：{error}")),
        }
    }
}

fn catalog(data: &Path) -> io::Result<Connection> {
    let dirs = UserDirs::current()?;
    if data != dirs.data_dir() {
        return Err(io::Error::other("数据目录与当前生效的配置不匹配"));
    }
    let config = dirs.config_dir();
    let directory = open_existing(&config)?;
    let pin = || {
        task_cache::open_record(&directory, DATABASE_FILE.as_ref())?
            .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "安装凭据库文件缺失"))
    };
    // 数据库必须是经核对的当前用户普通文件，
    // SQLite 仍从正常名称定位其 WAL。
    let before = pin()?.metadata()?;
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(config.join(DATABASE_FILE), flags).map_err(io::Error::other)?;
    let after = pin()?.metadata()?;
    let named = open_existing(&config)?.metadata()?;
    let held = directory.metadata()?;
    // 数据库备份还原和存储迁移都可能替换目录项，
    // 两端身份只要变化就放弃这次读取。
    if (before.dev(), before.ino(), held.dev(), held.ino()) != (after.dev(), after.ino(), named.dev(), named.ino()) {
        return Err(io::Error::other("盘点期间业务数据库位置发生变化"));
    }
    Ok(db)
}
