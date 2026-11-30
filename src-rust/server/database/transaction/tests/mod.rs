//! 通过真实 SQLite 约束、回滚拒绝和回调展开验证事务边界。

use super::*;
use crate::server::database::Database;
use rusqlite::hooks::{AuthAction, AuthContext, Authorization, TransactionOperation};
use std::{
    error::Error,
    panic::{AssertUnwindSafe, catch_unwind},
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;

/// 关系表取自独立测试 SQL，正式迁移目录不会打包这份约束样例。
fn setup() -> Result<(TempDir, Database), Box<dyn Error>> {
    let dir = tempfile::tempdir()?;
    let mut database = Database::open_at(&dir.path().join("test.db"))?;
    database.write_transaction(|tx| {
        tx.execute_batch(include_str!("fixtures/V2__relations.sql"))?;
        Ok(())
    })?;
    // 用例持有目录守卫，关闭连接后仍能重新打开同一份数据库核对回滚结果。
    Ok((dir, database))
}

/// 事务结束后从普通连接读取，避免把事务内部可见的未提交行误认为持久数据。
fn count(database: &mut Database) -> DatabaseResult<i64> {
    let total = database.connection()?.query_row("SELECT count(*) FROM parent", [], |row| row.get::<_, i64>(0))?;
    Ok(total)
}

/// 两个成功写入一同提交。回调在第一次写后返回错误时，该次写入也必须被撤销。
#[test]
fn commit_and_rollback_have_distinct_persistent_results() -> TestResult {
    let (_dir, mut database) = setup()?;
    let value = database.write_transaction(|tx| {
        tx.execute_batch("INSERT INTO parent VALUES (1); INSERT INTO parent VALUES (2)")?;
        Ok(42)
    })?;
    assert_eq!(value, 42);
    let failed = database.write_transaction(|tx| {
        tx.execute_batch("INSERT INTO parent VALUES (3); INSERT INTO parent VALUES (1)")?;
        Ok(())
    });
    assert!(failed.is_err());
    assert_eq!(count(&mut database)?, 2);
    Ok(())
}

/// 延迟外键的插入能成功，约束直到提交才失败。失败后同一连接应当可以继续使用。
#[test]
fn deferred_constraint_at_commit_rolls_back_all_rows() -> TestResult {
    let (_dir, mut database) = setup()?;
    let error = database
        .write_transaction(|tx| {
            tx.execute_batch("INSERT INTO parent VALUES (1); INSERT INTO child VALUES (1, 99)")?;
            Ok(())
        })
        .unwrap_err();
    assert!(error.to_string().contains("提交数据库事务"));
    // 第一次插入满足约束，仍必须随第二次插入一并撤销。
    assert_eq!(count(&mut database)?, 0);
    database.write_transaction(|_| Ok(()))?;
    Ok(())
}

/// 通过 SQLite 自己的授权器只拒绝 ROLLBACK，不使用模拟的错误结果。
fn deny_rollback(ctx: AuthContext<'_>) -> Authorization {
    match ctx.action {
        AuthAction::Transaction { operation: TransactionOperation::Rollback } => Authorization::Deny,
        _ => Authorization::Allow,
    }
}

/// 回滚被引擎拒绝时，仍在事务内的连接必须退出服务，不能交给下一个调用者。
#[test]
fn failed_rollback_keeps_both_errors_and_requires_reopening() -> TestResult {
    let (dir, mut database) = setup()?;
    let conn = database.connection()?;
    // 在事务借用连接前安装授权器；BEGIN 和 INSERT 均允许，只拒绝实际回滚。
    conn.authorizer(Some(deny_rollback))?;
    let error = run(conn, |tx| {
        tx.execute_batch("INSERT INTO parent VALUES (1)")?;
        Err::<(), _>(DatabaseError::new("业务写入失败", "原始原因"))
    })
    .unwrap_err();
    let diagnostic = error.to_string();
    assert!(diagnostic.contains("回滚失败"));
    assert!(diagnostic.contains("原始原因"));
    assert!(database.connection().is_err());
    // 关闭带有未提交事务的 SQLite 连接后，重新打开只能读到已提交数据。
    database.shutdown()?;
    let mut reopened = Database::open_at(&dir.path().join("test.db"))?;
    assert_eq!(count(&mut reopened)?, 0);
    Ok(())
}

/// 回调展开和 SQL 试图直接提交是不同出口，二者都要释放锁并保留原始行数。
#[test]
fn panic_and_early_commit_cannot_publish_partial_writes() -> TestResult {
    let (_dir, mut database) = setup()?;
    let panic = catch_unwind(AssertUnwindSafe(|| {
        database.write_transaction::<()>(|tx| {
            tx.execute_batch("INSERT INTO parent VALUES (1)")?;
            panic!("中止业务写入");
        })
    }));
    assert!(panic.is_err());
    let early = database.write_transaction(|tx| {
        tx.execute_batch("INSERT INTO parent VALUES (2); COMMIT")?;
        Ok(())
    });
    assert!(early.is_err());
    assert_eq!(count(&mut database)?, 0);
    // 展开和拒绝提前提交之后，事务钩子仍须允许下一次合法写入真正提交。
    database.write_transaction(|tx| {
        let inserted = tx.execute("INSERT INTO parent VALUES (3)", [])?;
        assert_eq!(inserted, 1);
        Ok(())
    })?;
    assert_eq!(count(&mut database)?, 1);
    Ok(())
}

/// OR ROLLBACK 可由 SQLite 隐式结束整个事务；回调即使尝试补写也不能留下自动提交的行。
#[test]
fn a_retry_after_implicit_rollback_cannot_escape_the_transaction() -> TestResult {
    let (_dir, mut database) = setup()?;
    let retried = database.write_transaction(|tx| {
        tx.execute_batch("INSERT INTO parent VALUES (1)")?;
        let conflict = tx.execute_batch("INSERT OR ROLLBACK INTO parent VALUES (1)");
        assert!(conflict.is_err());
        tx.execute_batch("INSERT INTO parent VALUES (2)")?;
        Ok(())
    });
    assert!(retried.is_err());
    assert_eq!(count(&mut database)?, 0);
    Ok(())
}
