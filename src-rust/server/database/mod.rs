//! App 持有数据库，借用连接的语句和事务结束后才能显式关闭它。

mod cache;
pub(crate) use cache::CacheEntry;
mod connection;
mod migration;
mod tools;
mod transaction;
pub(super) use migration::{current_version, initialized_table, known_table, verify_history, verify_snapshot};
pub(in crate::server) use migration::{pre_refactor, stage_pre_refactor};
pub use tools::{DATABASE_USAGE, database_command};
#[cfg(ssmt4_database_dev)]
pub use tools::ui_onboarding;

use connection::guarded;
use rusqlite::Connection;
use std::{error::Error, fmt, path::Path};

pub(crate) type DatabaseResult<T> = Result<T, DatabaseError>;

/// 单列查询保留 SQLite 的列类型和 NULL 检查，调用方决定是否接受缺行。
pub(crate) fn first_column<T: rusqlite::types::FromSql>(row: &rusqlite::Row<'_>) -> rusqlite::Result<T> {
    row.get::<_, T>(0)
}

// 两类安装共用活动配置库；游戏路径、临时缓存不能参与数据库位置的选择。
pub(crate) fn for_user() -> std::io::Result<Database> {
    let config = super::config::Config::for_user()?;
    Database::open_at(&config.directory().join(super::config::DATABASE_FILE)).map_err(std::io::Error::other)
}
/// 保留出错的阶段和原始原因，启动入口可将整条错误链交给 Core。
#[derive(Debug)]
pub(crate) struct DatabaseError {
    operation: String,
    cause: Box<dyn Error + Send + Sync>,
}

impl DatabaseError {
    fn new(operation: impl Into<String>, cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        Self { operation: operation.into(), cause: cause.into() }
    }

    // 只暴露业务库的固定文件名。自定义数据库、测试路径和父目录不进入上下文。
    fn at_file(stage: &str, path: &Path, cause: impl Into<Box<dyn Error + Send + Sync>>) -> Self {
        let name = match path.file_name().and_then(|name| name.to_str()) {
            Some(super::config::DATABASE_FILE) => super::config::DATABASE_FILE,
            _ => "业务库文件",
        };
        Self::new(format!("{stage} {name}"), cause)
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.operation, self.cause)
    }
}

impl Error for DatabaseError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.cause.as_ref())
    }
}

impl From<rusqlite::Error> for DatabaseError {
    fn from(error: rusqlite::Error) -> Self {
        Self::new("SQLite 操作失败", error)
    }
}

impl From<std::io::Error> for DatabaseError {
    fn from(error: std::io::Error) -> Self {
        Self::new("还原业务数据", error)
    }
}

#[derive(Debug)]
pub(crate) struct Database {
    connection: Connection,
}

impl Database {
    /// 调用方提供 Config 确定的文件位置，父目录不存在或不可写时返回打开错误。
    pub(crate) fn open_at(path: &Path) -> DatabaseResult<Self> {
        #[cfg(ssmt4_database_dev)]
        if crate::development_resources().is_some() {
            super::config::check_development_database_path(path).map_err(|error| DatabaseError::at_file("核对开发数据库", path, error))?;
        }
        let connection = connection::open_file(path).map_err(|error| DatabaseError::at_file("打开数据库", path, error))?;
        let mut database = Self { connection };
        // 只有迁移提交后才把连接交给调用方，失败时这个局部所有者自动关闭文件。
        migration::apply(database.connection()?, Some(path)).map_err(|error| DatabaseError::at_file("迁移数据库", path, error))?;
        Ok(database)
    }

    // 启动核对仅借用其他原业务已迁移的连接，不创建数据库，也不补做无关迁移。
    pub(super) fn open_recovery_at(path: &Path) -> DatabaseResult<Self> {
        let connection = connection::open_existing(path).map_err(|error| DatabaseError::at_file("打开待核对的业务数据库", path, error))?;
        Ok(Self { connection })
    }

    /// 同一所有者独占借用连接，业务事务与关闭无法并行使用该句柄。
    pub(crate) fn connection(&mut self) -> DatabaseResult<&mut Connection> {
        self.read_connection()?;
        Ok(&mut self.connection)
    }

    /// 已持有业务状态锁的读者复用启动时的连接，不在每次轮询时重新争迁移写锁。
    pub(crate) fn read_connection(&self) -> DatabaseResult<&Connection> {
        if !self.connection.is_autocommit() {
            return Err(DatabaseError::new("获取数据库连接", "存在未结束的事务，请关闭连接后重新打开"));
        }
        Ok(&self.connection)
    }

    /// 回调返回错误时撤销本次写入。回调借用事务，不负责提交，也不能泄露仍在使用的语句。
    pub(crate) fn write_transaction<T>(&mut self, work: impl FnOnce(&rusqlite::Transaction<'_>) -> DatabaseResult<T>) -> DatabaseResult<T> {
        guarded(self.connection()?, work, |_, _| Ok(()))
    }

    /// 消耗连接所有权，将 SQLite 的关闭错误交回调用者。
    pub(crate) fn shutdown(self) -> DatabaseResult<()> {
        connection::close_file(self.connection)
    }
}
