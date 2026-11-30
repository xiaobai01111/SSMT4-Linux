//! 通过真实命令验证引导状态来自已提交的业务库，不从参数或错误回退生成。

use super::{App, TestResult, assert_launcher_baseline, fresh_database, seed};
use anyhow::Context;
use rusqlite::TransactionBehavior;
use serde_json::{Value, json};
use std::{
    fs, io,
    path::{Path, PathBuf},
    process::Command,
};

const CORRUPT_SQLITE: &[u8] = b"not a SQLite database";

// 工作树与模拟 HOME 使用不同的根，同一个助手进程不能借用另一个档案的数据库。
fn worktree(app: &App) -> io::Result<PathBuf> {
    let worktree = app.dir.path().join("worktree");
    fs::create_dir_all(worktree.join("resource"))?;
    Ok(worktree)
}

// 复用监督器实际传给 Electron 助手的两个字段；不能靠测试进程当前目录选择数据库。
fn development_command(app: &App, worktree: &Path) -> Command {
    let mut command = app.command();
    command.env("SSMT4_DESKTOP_PORT", "3100").env(ssmt4_linux::RESOURCE_ENV, worktree.join("resource"));
    command
}

fn database(worktree: &Path) -> PathBuf {
    worktree.join(".SSMT4-Linux/config/ssmt4.sqlite3")
}

// 只有显式开发迁移负责建表。读取前先迁移，以免让查询承担隐式建库职责。
fn migrate(app: &App, worktree: &Path) -> TestResult {
    let out = app.command().current_dir(worktree).args(["db", "dev-migrate"]).output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    Ok(())
}

// 核对完整协议对象，避免把包声明版本或不受支持的附加字段误作构建回执。
fn assert_reply(mut command: Command, args: &[&str], status: &str) -> TestResult {
    let out = command.arg("ui-onboarding").args(args).output()?;
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let value: Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(value, json!({"status": status, "version": env!("SSMT4_VERSION")}));
    Ok(())
}

// 错误时 stdout 保留为空，调用方不能拿到可被当成成功的数据。
fn assert_rejected(mut command: Command, args: &[&str]) -> TestResult {
    let out = command.arg("ui-onboarding").args(args).output()?;
    assert!(!out.status.success());
    assert!(out.stdout.is_empty());
    Ok(())
}

// 同一损坏档案既不能提供状态，也不能借写入口恢复成看似有效的状态。
fn assert_unavailable(app: &App, worktree: &Path) -> TestResult {
    assert_rejected(development_command(app, worktree), &[])?;
    assert_rejected(development_command(app, worktree), &["complete"])
}

fn assert_database_bytes(path: &Path, expected: &[u8]) -> TestResult {
    let actual = fs::read(path).with_context(|| format!("读取数据库夹具 {}", path.display()))?;
    assert!(actual == expected, "数据库夹具发生意外变化：{}", path.display());
    Ok(())
}

fn assert_unavailable_without_mutation(app: &App, worktree: &Path, original: &Path) -> TestResult {
    // 退出码不足以证明安全：如果助手在拒绝前已经写过，原文件必须能反映变化。
    let before = fs::read(original).with_context(|| format!("读取拒绝前的数据库夹具 {}", original.display()))?;
    assert_unavailable(app, worktree)?;
    assert_database_bytes(original, &before)
}

// 确认夹具确实进入预期状态，避免把夹具没写成功误判为助手拒绝。
fn change_fixture(db: &rusqlite::Connection, sql: &str, expected: usize) -> TestResult {
    let changed = db.execute(sql, []).with_context(|| format!("修改引导状态夹具：{sql}"))?;
    assert_eq!(changed, expected, "引导状态夹具受影响行数不符：{sql}");
    Ok(())
}

#[test]
fn reads_committed_onboarding_state_without_a_write_lock() -> TestResult {
    let (app, production) = fresh_database()?;
    assert_launcher_baseline(&production)?;
    assert_rejected(app.command(), &[])?;
    let worktree = worktree(&app)?;
    migrate(&app, &worktree)?;
    let mut db = rusqlite::Connection::open(database(&worktree))?;
    assert_eq!(db.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))?, 2);
    let seeded: String = db.query_row("SELECT status FROM ui_onboarding WHERE singleton=1", [], |row| row.get(0))?;
    assert_eq!(seeded, "started");
    let command = || development_command(&app, &worktree);
    // 持有写锁且未提交时，另一个进程只可读取已经落盘的 started。
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    change_fixture(&tx, "UPDATE ui_onboarding SET status='completed' WHERE singleton=1", 1)?;
    assert_reply(command(), &[], "started")?;
    assert_rejected(command(), &["complete"])?;
    let committed = tx.commit();
    assert!(committed.is_ok(), "提交引导状态夹具失败：{committed:?}");
    assert_reply(command(), &[], "completed")?;
    assert_launcher_baseline(&production)?;
    assert_rejected(app.command(), &[])
}

#[test]
fn completion_is_durable_and_development_only() -> TestResult {
    let app = App::new()?;
    let worktree = worktree(&app)?;
    migrate(&app, &worktree)?;
    let path = database(&worktree);
    // 默认档案准备成可写的同构副本；如果助手误选此路径，不能只靠 V1 缺表挡住写入。
    fs::copy(&path, app.database())?;
    let production = fs::read(app.database())?;
    let command = || development_command(&app, &worktree);
    assert_rejected(app.command(), &["complete"])?;
    assert_rejected(command(), &["completed"])?;
    assert_rejected(command(), &["complete", "/arbitrary/database"])?;
    assert_reply(command(), &[], "started")?;
    assert_reply(command(), &["complete"], "completed")?;
    // 每次调用重启助手；回读必须看到已提交结果，重试不能再次修改开发库。
    let completed = fs::read(&path)?;
    assert_reply(command(), &[], "completed")?;
    assert_reply(command(), &["complete"], "completed")?;
    assert_database_bytes(&path, &completed)?;
    assert_database_bytes(&app.database(), &production)
}

#[test]
fn rejects_database_alias_to_default_profile() -> TestResult {
    let app = App::new()?;
    let worktree = worktree(&app)?;
    migrate(&app, &worktree)?;
    let default_database = app.database();
    // 配置目录本身未重叠，主库硬链接仍必须由文件级隔离拒绝。
    fs::hard_link(database(&worktree), &default_database)?;
    assert_unavailable_without_mutation(&app, &worktree, &default_database)
}

#[test]
fn does_not_migrate_existing_production_schema_in_development_layout() -> TestResult {
    let (app, production) = fresh_database()?;
    assert_launcher_baseline(&production)?;
    let worktree = worktree(&app)?;
    let path = database(&worktree);
    fs::create_dir_all(path.parent().expect("开发数据库目录"))?;
    // 独立同名库可以仍停在 V1；完成动作不能代替宿主的开发迁移。
    fs::copy(app.database(), &path)?;
    assert_unavailable_without_mutation(&app, &worktree, &path)
}

#[test]
fn rejects_missing_or_corrupt_database_without_initializing_it() -> TestResult {
    let app = App::new()?;
    let worktree = worktree(&app)?;
    let path = database(&worktree);
    assert_unavailable(&app, &worktree)?;
    assert!(!path.try_exists()?);
    fs::create_dir_all(path.parent().expect("开发数据库目录"))?;
    // 无法解析的 SQLite 原件不能被查询替换成一个新的 started 库。
    seed(&path, CORRUPT_SQLITE)?;
    assert_unavailable(&app, &worktree)?;
    assert_database_bytes(&path, CORRUPT_SQLITE)?;
    // 检查开发库失败后仍不能在 HOME 创建普通库作为回退。
    assert!(!app.database().try_exists()?);
    Ok(())
}

#[test]
fn rejects_invalid_or_missing_onboarding_row() -> TestResult {
    let app = App::new()?;
    let worktree = worktree(&app)?;
    migrate(&app, &worktree)?;
    let db = rusqlite::Connection::open(database(&worktree))?;
    // 刻意绕过约束模拟外部破坏；读写都必须拒绝而不是补播种。
    db.pragma_update(None, "ignore_check_constraints", true)?;
    change_fixture(&db, "UPDATE ui_onboarding SET status='unknown'", 1)?;
    assert_unavailable(&app, &worktree)?;
    change_fixture(&db, "UPDATE ui_onboarding SET status='started'", 1)?;
    change_fixture(&db, "INSERT INTO ui_onboarding VALUES (2, 'completed')", 1)?;
    assert_unavailable(&app, &worktree)?;
    change_fixture(&db, "DELETE FROM ui_onboarding", 2)?;
    assert_unavailable(&app, &worktree)?;
    let rows: i64 = db.query_row("SELECT count(*) FROM ui_onboarding", [], |row| row.get(0))?;
    assert_eq!(rows, 0);
    Ok(())
}
