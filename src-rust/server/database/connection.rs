//! 本地文件连接只设置连接级选项，数据库结构由迁移器管理。

use super::{DatabaseError, DatabaseResult};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
use rusqlite::{Connection, OpenFlags, Transaction};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::{ffi::OsStr, time::Duration};

use super::pinned::Directory;

pub(super) enum WriteMode {
    Migrate { create: bool },
    NoWait,
}

pub(super) fn open_configured(directory: &Directory, name: &OsStr, mode: WriteMode) -> rusqlite::Result<Connection> {
    let write = OpenFlags::SQLITE_OPEN_READ_WRITE;
    let (flags, timeout) = match mode {
        WriteMode::Migrate { create: true } => (write | OpenFlags::SQLITE_OPEN_CREATE, Duration::from_secs(5)),
        WriteMode::Migrate { create: false } => (write, Duration::from_secs(5)),
        // 后台或已固定文件的维护不补建数据库，也不等待有冲突的连接。
        WriteMode::NoWait => (write, Duration::ZERO),
    };
    let connection = directory.open_vfs(name, flags, false)?;
    connection.busy_timeout(timeout)?;
    connection.pragma_update(None, "foreign_keys", true)?;
    Ok(connection)
}

pub(super) fn open_reader(directory: &Directory, name: &OsStr, diagnostic: bool) -> rusqlite::Result<Connection> {
    let connection = directory.open_vfs(name, OpenFlags::SQLITE_OPEN_READ_ONLY, diagnostic)?;
    connection.set_db_config(rusqlite::config::DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)?;
    Ok(connection)
}

/// 显式关闭可报告驱动错误，提早退出时仍由 Connection 的析构释放资源。
pub(super) fn close_file(connection: Connection) -> DatabaseResult<()> {
    let closed = connection.close();
    closed.map_err(|(_, error)| DatabaseError::new("关闭数据库", error))
}

/// 让 SQLite 识别事务指令和连接级操作，SQL 注释、字符串与触发器中的 END 不受误判。
fn authorize(context: AuthContext<'_>) -> Authorization {
    match context.action {
        // 不允许脚本自行提交，也不把另一个数据库的写入纳入本地迁移。
        AuthAction::Transaction { .. } | AuthAction::Savepoint { .. } | AuthAction::Attach { .. } | AuthAction::Detach { .. } => {
            Authorization::Deny
        }
        AuthAction::Pragma { pragma_name, pragma_value: Some(_) }
            if [
                "user_version",
                "application_id",
                "schema_version",
                "writable_schema",
                "foreign_keys",
                "ignore_check_constraints",
                "journal_mode",
            ]
            .iter()
            .any(|name| pragma_name.eq_ignore_ascii_case(name)) =>
        {
            Authorization::Deny
        }
        _ => Authorization::Allow,
    }
}

// 钩子属于连接。回调结束或展开时，须先允许事务管理器收尾，再由事务守卫处理回滚。
struct CallbackScope<'a>(&'a AtomicBool);

impl Drop for CallbackScope<'_> {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

// 事务管理器与回调共享同一连接，只有回调准备 SQL 时需要限制可执行的指令。
fn install_authorizer(connection: &mut Connection, active: Arc<AtomicBool>) -> rusqlite::Result<()> {
    connection.authorizer(Some(
        move |ctx: AuthContext<'_>| {
            if active.load(Ordering::Relaxed) { authorize(ctx) } else { Authorization::Allow }
        },
    ))
}

/// rusqlite 在创建事务前接受钩子的独占注册。只在执行调用方 SQL 期间启用限制。
pub(super) fn guarded<T>(
    connection: &mut Connection,
    body: impl FnOnce(&Transaction<'_>) -> DatabaseResult<T>,
    finish: impl FnOnce(&Transaction<'_>, &T) -> DatabaseResult<()>,
) -> DatabaseResult<T> {
    // 钩子需要可独立持有的状态；SQLite 在独占连接上同步调用它们。
    let active = Arc::new(AtomicBool::new(false));
    install_authorizer(connection, Arc::clone(&active))?;
    let checking = Arc::clone(&active);
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        // OR ROLLBACK 可隐式结束事务，此时仍要否决回调补写造成的自动提交。
        connection.commit_hook(Some(move || checking.load(Ordering::Relaxed)))?;
        super::transaction::run(connection, |tx| {
            let value = {
                active.store(true, Ordering::Relaxed);
                let _scope = CallbackScope(&active);
                body(tx)?
            };
            // 只有受信任的管理器可在同一事务中设置迁移版本，随后再提交。
            finish(tx, &value)?;
            Ok(value)
        })
    }));
    // 授权器属于连接而非事务，必须在恢复普通连接使用前解除。
    let commit_hook = connection.commit_hook(None::<fn() -> bool>);
    let authorizer = connection.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
    commit_hook?;
    authorizer?;
    match outcome {
        Ok(result) => result,
        Err(panic) => resume_unwind(panic),
    }
}

#[cfg(test)]
mod tests {
    use crate::server::database::Database;
    use std::error::Error;

    /// 在真实文件上关闭并重新打开，确认每次连接都启用了外键检查。
    #[test]
    fn file_connection_can_be_used_closed_and_reopened() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("test.sqlite3");
        for _ in 0..2 {
            let mut database = Database::open_at(&path)?;
            let enabled = database.connection()?.pragma_query_value(None, "foreign_keys", |row| row.get::<_, i64>(0))?;
            assert_eq!(enabled, 1);
            database.shutdown()?;
        }
        Ok(())
    }

    /// 路径指向目录时必须保留 SQLite 的打开错误，不能回退到临时内存数据库。
    #[test]
    fn open_failure_identifies_the_stage_and_preserves_the_driver_error() -> Result<(), Box<dyn Error>> {
        let directory = tempfile::tempdir()?;
        let error = Database::open_at(directory.path()).unwrap_err();
        // 底层 SQLite 错误可供调用方检查；上层操作上下文不能嵌入用户目录。
        assert_eq!(error.operation, "打开数据库 业务库文件");
        assert!(error.source().is_some_and(|cause| cause.is::<rusqlite::Error>()));
        Ok(())
    }
}
