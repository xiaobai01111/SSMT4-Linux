//! App 持有数据库，借用连接的语句和事务结束后才能显式关闭它。

mod cache;
pub(crate) use cache::CacheEntry;
mod connection;
mod migration;
mod pinned;
mod startup;
mod tools;
mod transaction;
pub(super) use migration::{backup_snapshot_in, current_version, initialized_table, known_table, verify_history, verify_snapshot};
pub(in crate::server) use migration::{pre_refactor, stage_pre_refactor_in};
pub(super) use pinned::PinnedConnection;
#[cfg(ssmt4_database_dev)]
pub use tools::ui_onboarding;
pub use tools::{DATABASE_USAGE, database_command};

use connection::guarded;
use rusqlite::Connection;
use std::{error::Error, ffi::OsStr, fmt, fs::File, io, path::Path, time::Duration};

use super::config::{DATABASE_FILE, database_file_exists};
use pinned::Directory;
pub(crate) type DatabaseResult<T> = Result<T, DatabaseError>;

/// 单列查询保留 SQLite 的列类型和 NULL 检查，调用方决定是否接受缺行。
pub(crate) fn first_column<T: rusqlite::types::FromSql>(row: &rusqlite::Row<'_>) -> rusqlite::Result<T> {
    row.get::<_, T>(0)
}

// 两类安装共用活动配置库；游戏路径、临时缓存不能参与数据库位置的选择。
pub(crate) fn for_user() -> std::io::Result<Database> {
    let config = super::config::Config::for_user()?;
    for_config(&config)
}

// 独立命令也允许真实首启；已存在的库直接打开，丢失的旧库不能由查询命令补建。
pub(super) fn for_config(config: &super::config::Config) -> std::io::Result<Database> {
    let directory = config.directory_handle();
    let first = !database_file_exists(directory, crate::development_resources().is_some())?
        && matches!(super::metadata::first_database(), Ok(true));
    Database::open_user_at(directory, first).map_err(io::Error::other)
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
    // 保留 /proc 目录引用直到连接关闭，包括 WAL/日志的结算。
    _directory: Directory,
}

struct MigrationOpen {
    first: bool,
    check_sidecars: bool,
}

impl Database {
    /// 供私有暂存库使用。活动库必须通过核验目录的入口打开。
    pub(crate) fn open_at(path: &Path) -> DatabaseResult<Self> {
        let parent = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        let directory = super::filesystem::open_existing(parent)?;
        let name = path.file_name().ok_or_else(|| io::Error::other("数据库文件名为空"))?;
        #[cfg(ssmt4_database_dev)]
        if crate::development_resources().is_some() {
            super::config::check_development_database_file(&directory, name)
                .map_err(|error| DatabaseError::at_file("核对开发数据库", path, error))?;
        }
        Self::open_named_in(&directory, name)
    }

    pub(super) fn open_named_in(directory: &File, name: &OsStr) -> DatabaseResult<Self> {
        Self::open_migrating(directory, name, MigrationOpen { first: true, check_sidecars: false })
    }

    fn require_business_access() -> DatabaseResult<()> {
        if std::env::var_os(crate::DESKTOP_DATABASE_UNAVAILABLE).is_some() {
            return Err(DatabaseError::new("业务数据库未就绪", "本次启动未能核验数据库；请在异常处理中查看，原件保留"));
        }
        Ok(())
    }

    // 只有首启或显式维护拥有建库权限，业务助手不能补建丢失的库。
    pub(super) fn open_user_at(directory: &File, first: bool) -> DatabaseResult<Self> {
        Self::require_business_access()?;
        Self::open_active(directory, first, false)
    }

    pub(super) fn open_startup_at(directory: &File, first: bool) -> DatabaseResult<Self> {
        Self::open_active(directory, first, true)
    }

    fn open_active(directory: &File, first: bool, startup: bool) -> DatabaseResult<Self> {
        let path = Path::new(DATABASE_FILE);
        let present = database_file_exists(directory, crate::development_resources().is_some())
            .map_err(|error| DatabaseError::at_file("核对数据库和伴随文件", path, error))?;
        if !present && !first {
            return Err(DatabaseError::at_file("业务数据库缺失，禁止自动重建", path, "请在异常处理页核对原库或重建预览"));
        }
        // 首启允许建库，但只有已存在的活动库可能有需要保护的事务现场。
        Self::open_migrating(directory, path.as_os_str(), MigrationOpen { first, check_sidecars: startup && present })
    }

    fn open_migrating(directory: &File, name: &OsStr, mode: MigrationOpen) -> DatabaseResult<Self> {
        let path = Path::new(name);
        let directory = Directory::pin(directory)?;
        let mut connection = connection::open_configured(&directory, name, connection::WriteMode::Migrate { create: mode.first })
            .map_err(|error| DatabaseError::at_file("打开数据库", path, error))?;
        if mode.check_sidecars {
            startup::check(&directory, &mut connection).map_err(|error| DatabaseError::at_file("启动前核对事务现场", path, error))?;
        }
        // 连接和迁移备份都从同一个已固定目录解析；备份失败不能开始执行迁移。
        migration::apply(&mut connection, &|expected| migration::before_upgrade(&directory, name, expected), mode.first)
            .map_err(|error| DatabaseError::at_file("迁移数据库", path, error))?;
        Ok(Self { connection, _directory: directory })
    }

    // 后台恢复不建库、不迁移；争写锁时立即让出后台任务租约。
    pub(super) fn open_recovery_in(directory: &File) -> DatabaseResult<Self> {
        Self::require_business_access()?;
        let path = Path::new(DATABASE_FILE);
        database_file_exists(directory, crate::development_resources().is_some())
            .map_err(|error| DatabaseError::at_file("核对待恢复数据库", path, error))?;
        let directory = Directory::pin(directory)?;
        let connection = connection::open_configured(&directory, path.as_os_str(), connection::WriteMode::NoWait)
            .map_err(|error| DatabaseError::at_file("打开待核对的业务数据库", path, error))?;
        Ok(Self { connection, _directory: directory })
    }

    pub(super) fn open_read_only_in(directory: &File) -> DatabaseResult<Self> {
        Self::open_reading(directory, false)
    }

    fn open_reading(directory: &File, diagnostic: bool) -> DatabaseResult<Self> {
        let path = Path::new(DATABASE_FILE);
        // 诊断与普通只读连接共享固定目录，但诊断也不能创建 WAL 的共享索引。
        let directory = Directory::pin(directory)?;
        let connection = connection::open_reader(&directory, path.as_os_str(), diagnostic)
            .map_err(|error| DatabaseError::at_file("只读打开数据库", path, error))?;
        Ok(Self { connection, _directory: directory })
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
        let Self { connection, _directory } = self;
        connection::close_file(connection)
    }
}

// 原卷上的业务观察允许 SQLite 正常使用 WAL/共享索引，但不能写主库或关闭时 checkpoint。
pub(super) fn open_snapshot_in(directory: &File, name: &OsStr) -> DatabaseResult<PinnedConnection> {
    let anchor = Directory::pin(directory)?;
    let connection =
        connection::open_reader(&anchor, name, false).map_err(|error| DatabaseError::at_file("只读打开数据库", Path::new(name), error))?;
    connection.busy_timeout(Duration::ZERO)?;
    Ok(PinnedConnection::new(connection, anchor))
}

pub(super) fn open_existing_in(directory: &File, name: &OsStr) -> DatabaseResult<PinnedConnection> {
    let anchor = Directory::pin(directory)?;
    let connection = connection::open_configured(&anchor, name, connection::WriteMode::NoWait)
        .map_err(|error| DatabaseError::at_file("打开既有数据库", Path::new(name), error))?;
    Ok(PinnedConnection::new(connection, anchor))
}
