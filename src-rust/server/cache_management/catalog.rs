//! 盘点借活动配置库读取业务证明。不初始化数据库，也不在目录离线时运行迁移。

use super::Inventory;
use crate::server::{
    database::Database,
    filesystem::{UserDirs, locations},
};
use rusqlite::Connection;
use std::{io, path::Path};

// 生产持有经授权的只读库；测试夹具直接提供隔离的连接，不访问当前用户布局。
pub(super) enum Catalog {
    Active(Database),
    #[cfg(test)]
    Fixture(Connection),
}

impl Inventory {
    pub(crate) fn database(&self) -> Option<&Connection> {
        // 所有借用仅在本轮盘点有效，不重新打开或升级文件。
        match self.catalog.as_ref()? {
            Catalog::Active(db) => db.read_connection().ok(),
            #[cfg(test)]
            Catalog::Fixture(db) => Some(db),
        }
    }

    pub(crate) fn database_error(&self) -> io::Error {
        io::Error::other(self.catalog_issue.as_deref().unwrap_or("业务数据库不可用").to_owned())
    }

    #[cfg(test)]
    pub(crate) fn with_database(db: Connection) -> Self {
        Self { catalog: Some(Catalog::Fixture(db)), ..Self::default() }
    }

    pub(super) fn open_catalog(&mut self, data: &Path) {
        // 普通下载不依赖安装库。仅需要数据库凭据的来源把故障计入自己的扫描结果。
        match catalog(data) {
            Ok(db) => self.catalog = Some(Catalog::Active(db)),
            Err(error) => self.catalog_issue = Some(format!("无法读取活动业务数据库：{error}")),
        }
    }
}

fn catalog(data: &Path) -> io::Result<Database> {
    // 盘外的同名目录不能借用当前配置库作为它的业务证明。
    let dirs = UserDirs::current()?;
    if data != dirs.data_dir() {
        return Err(io::Error::other("数据目录与当前生效的配置不匹配"));
    }
    let directory = locations::read_config_root()?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "安装凭据库文件缺失"))?;
    Database::open_read_only_in(&directory).map_err(io::Error::other)
}
