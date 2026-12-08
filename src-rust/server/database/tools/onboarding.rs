//! 引导状态只跟随开发桌面已迁移的活动业务库，不参与建库和存储迁移。

use super::{Database, DatabaseError, DatabaseResult, inspect, migration};
use crate::server::{
    config::{DATABASE_FILE, database_file_exists},
    development,
    filesystem::locations,
};
use rusqlite::{Connection, TransactionBehavior, types::ValueRef};
use std::{
    ffi::OsString,
    fs::File,
    io::{self, Write},
    path::Path,
};

// 在获取布局和锁之前拒绝非法调用，包括多余路径参数。
fn parse(mut args: impl Iterator<Item = OsString>) -> io::Result<bool> {
    match args.next() {
        None => Ok(false),
        Some(verb) if verb == "complete" && args.next().is_none() => Ok(true),
        _ => Err(io::Error::new(io::ErrorKind::InvalidInput, "用法：ssmt4-linux ui-onboarding [complete]")),
    }
}

/// 只接受固定完成动词；读写都使用宿主选定的档案，不能从参数指定路径。
pub fn ui_onboarding(args: impl Iterator<Item = OsString>, out: impl Write) -> io::Result<()> {
    let complete = parse(args)?;
    if development::storage_resources()?.is_none() {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "初始化引导仅供开发桌面使用"));
    }
    let status = if complete {
        // 写入期间同时固定活动开发布局和既有生产索引，不能与布局切换竞争。
        locations::with_development_database(false, |dirs| on_database(Some(dirs.open_config_root()?), mark_completed))?
    } else {
        on_database(locations::read_config_root()?, read_status)?
    };
    #[derive(serde::Serialize)]
    struct Reply {
        status: &'static str,
        version: &'static str,
    }
    Ok(serde_json::to_writer(out, &Reply { status, version: env!("SSMT4_VERSION") })?)
}

fn on_database(directory: Option<File>, work: impl FnOnce(&File) -> DatabaseResult<&'static str>) -> io::Result<&'static str> {
    let missing = || io::Error::new(io::ErrorKind::NotFound, "开发数据库尚未初始化");
    let directory = directory.ok_or_else(missing)?;
    // 主库和日志必须属于开发布局，拒绝链接、文件挂载及没有主库的日志。
    if !database_file_exists(&directory, true)? {
        return Err(missing());
    }
    work(&directory).map_err(io::Error::other)
}

fn read_status(directory: &File) -> DatabaseResult<&'static str> {
    // 历史、表定义和状态行必须来自同一个只读快照。
    inspect(directory, |db| {
        let version = migration::verify_history(db)?;
        if !migration::known_table(db, version, "ui_onboarding")? {
            return Err(DatabaseError::new("读取初始化引导", "引导状态表缺失或与开发迁移定义不符"));
        }
        status(db)
    })
}

fn status(db: &Connection) -> DatabaseResult<&'static str> {
    migration::require_development_marker(db)?;
    // 除缺行和无效值外，也要拒绝外部绕过约束写入的第二行。
    let status = db.query_row(
        "SELECT status FROM main.ui_onboarding WHERE singleton=1
         AND NOT EXISTS (SELECT 1 FROM main.ui_onboarding WHERE singleton<>1)",
        [],
        |row| {
            Ok(match row.get_ref(0)? {
                ValueRef::Text(b"started") => Some("started"),
                ValueRef::Text(b"completed") => Some("completed"),
                _ => None,
            })
        },
    )?;
    status.ok_or_else(|| DatabaseError::new("读取初始化引导", "引导状态值无效"))
}

fn mark_completed(directory: &File) -> DatabaseResult<&'static str> {
    let path = Path::new(DATABASE_FILE);
    let mut db = Database::open_recovery_in(directory)?;
    // 回执可能解锁业务菜单；回滚日志模式下也要同步日志删除后的目录项。
    let connection = db.connection()?;
    connection.pragma_update(None, "synchronous", "EXTRA")?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    // 写锁覆盖迁移核对和状态更新；结构核对也会排除能连带修改其他表的触发器。
    migration::verify_snapshot(&tx)?;
    if status(&tx)? == "started"
        && tx.execute("UPDATE main.ui_onboarding SET status='completed' WHERE singleton=1 AND status='started'", [])? != 1
    {
        return Err(DatabaseError::new("完成初始化引导", "未能更新唯一引导行"));
    }
    // 回执只能发生在提交之后；丢失回执后的重试不会再次修改该行。
    let committed = tx.commit();
    committed.map_err(|error| DatabaseError::at_file("提交初始化引导状态", path, error))?;
    db.shutdown()?;
    Ok("completed")
}
