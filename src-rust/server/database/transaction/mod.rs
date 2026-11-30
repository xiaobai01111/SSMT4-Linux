//! 迁移和业务写入共用 SQLite 写事务，回调结束与实际提交是两个独立的失败点。

use super::{DatabaseError, DatabaseResult};
use rusqlite::{Connection, Transaction, TransactionBehavior};

/// SQLite 在某些约束或 I/O 错误后已自动回滚，此时直接返回最初失败原因。
fn roll_back(tx: Transaction<'_>, cause: DatabaseError) -> DatabaseError {
    if tx.is_autocommit() {
        return cause;
    }
    let reverted = tx.rollback();
    match reverted {
        Ok(()) => cause,
        Err(error) => DatabaseError::new(format!("回滚失败（{error}）"), cause),
    }
}

/// IMMEDIATE 事务在调用业务回调前取得写锁，争锁失败时回调尚未执行。
pub(super) fn run<T>(connection: &mut Connection, body: impl FnOnce(&Transaction<'_>) -> DatabaseResult<T>) -> DatabaseResult<T> {
    let tx = connection
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(|error| DatabaseError::new("开始数据库写事务", error))?;
    let value = match body(&tx) {
        Ok(value) => value,
        Err(error) => return Err(roll_back(tx, error)),
    };
    // 保留守卫直到 COMMIT 返回，以便延迟约束在提交时失败后可以显式回滚并报告其结果。
    let committed = tx.execute_batch("COMMIT");
    match committed {
        Ok(()) => Ok(value),
        Err(error) => Err(roll_back(tx, DatabaseError::new("提交数据库事务", error))),
    }
}

#[cfg(test)]
mod tests;
