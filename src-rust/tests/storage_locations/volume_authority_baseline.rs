//! 正对照使用可升级的旧库和真实窗口握手，排除无效夹具导致的假拒绝。
use super::{DATABASE, SHARED_MEMORY, command, reading, reply, run, sample, seed, success};
use anyhow::{Context, Result};
use refinery_core::Migration;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader},
    path::Path,
    process::Stdio,
};

fn version(path: &Path) -> Result<i32> {
    let version = reading(path)?.pragma_query_value(None, "user_version", |row| row.get(0))?;
    Ok(version)
}

// 必须是当前迁移器认可的可升级历史，不用只会因损坏而被拒绝的随机 SQLite 文件。
pub(super) fn old_database(path: &Path, reference: &Path) -> Result<()> {
    const BASELINE: &str = include_str!("../../databases/baselines/V1__launcher.sql");
    let original = reading(reference)?;
    // 复用新库的真实迁移历史表结构；旧库只登记版本一及其原始 SQL 校验和。
    let ddl: String = original.query_row("SELECT sql FROM sqlite_schema WHERE name='refinery_schema_history'", [], |row| row.get(0))?;
    let migration = Migration::unapplied("V1__launcher.sql", BASELINE)?;
    let mut db = Connection::open(path)?;
    let tx = db.transaction()?;
    tx.execute_batch(&ddl)?;
    tx.execute_batch(BASELINE)?;
    let history_sql = "INSERT INTO refinery_schema_history VALUES (?1,?2,'2025-01-01T00:00:00Z',?3)";
    let history_rows = tx.execute(history_sql, params![migration.version(), migration.name(), migration.checksum().to_string()])?;
    assert_eq!(history_rows, 1);
    // 内容哨兵必须实际写入；它同时验证迁移没有用空的新库替换旧库。
    let data_rows = tx.execute("INSERT INTO proton_imports VALUES ('/fixture/legacy-proton')", [])?;
    assert_eq!(data_rows, 1);
    tx.pragma_update(None, "user_version", migration.version())?;
    let committed = tx.commit();
    committed.map_err(Into::into)
}

// 首行发出后仍持有真正的临时目录；EOF 应释放这个目录而不是删除活动档案。
pub(super) fn window(home: &Path) -> Result<Value> {
    let mut child = command(home).arg("metadata-session").env("TMPDIR", home).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut line = String::new();
    let read = BufReader::new(child.stdout.take().expect("元数据握手管道")).read_line(&mut line);
    let hello = serde_json::from_str::<Value>(&line);
    // 档案的可见性在 stdin 关闭前取证；只检查进程退出后的路径会漏过临时档案。
    let live = hello.as_ref().ok().and_then(|value| value["profile"].as_str()).map(fs::symlink_metadata);
    drop(child.stdin.take());
    assert!(child.wait()?.success(), "{line}");
    read?;
    let hello = hello?;
    // 正常窗口没有临时档案的生命周期要求。
    if hello["mode"] == "recovery" {
        let profile = Path::new(hello["profile"].as_str().context("缺少救援档案路径")?);
        assert!(live.context("临时档案未在握手时开放")??.is_dir());
        assert_eq!(profile.parent().and_then(Path::parent), Some(home));
        assert!(!profile.try_exists()?, "救援档案不应保留到下一轮");
    }
    Ok(hello)
}

#[test]
fn first_window_and_bound_storage_survive_a_corrupt_recovery_database() -> Result<()> {
    let home = tempfile::tempdir_in(SHARED_MEMORY)?;
    let base = home.path();
    let fixed = base.join(".SSMT4-Linux");
    // 先证明正常入口已绑定真实库和持久化窗口，再破坏固定恢复库。
    let profile = base.join(".local/share/ssmt4-linux/electron");
    let first = window(base)?;
    assert_eq!(first["mode"], "normal", "{first}");
    assert_eq!(first["databaseReady"], true, "{first}");
    assert_eq!(first["profile"], json!(profile));
    sample(profile.join("Preferences"), "{}")?;
    let index = fixed.join("Metadata/index.sqlite3");
    sample(&index, "损坏的固定库")?;
    // 报告需要人工注意不等同于业务库失去授权；两条路径必须分别核对。
    let healthy = window(base)?;
    assert_eq!(healthy["mode"], "normal", "{healthy}");
    assert_eq!(healthy["profile"], first["profile"]);
    assert_eq!(healthy["databaseReady"], true, "{healthy}");
    assert_eq!(healthy["observeBrowser"], false, "{healthy}");
    assert_eq!(healthy["reportAttention"], true, "{healthy}");
    success(run(base, &["db", "verify"])?);
    assert_eq!(reply(base, &["ui-preferences", "language", "en"])?["language"], "en");
    let retained = fs::read_to_string(index)?;
    assert_eq!(retained, "损坏的固定库");
    Ok(())
}

#[test]
fn authenticated_database_really_upgrades_the_legacy_fixture() -> Result<()> {
    let home = tempfile::tempdir_in(SHARED_MEMORY)?;
    let config = seed(home.path())?.join("config");
    let active = config.join(DATABASE);
    let old = config.join("known-old.sqlite3");
    // 拒绝用例只触碰未获授权的卷；这个对照只替换获准卷上的普通文件。
    old_database(&old, &active)?;
    assert_eq!(version(&old)?, 1);
    let replaced = fs::rename(old, &active);
    replaced?;
    success(run(home.path(), &["db", "migrate"])?);
    assert!(version(&active)? > 1);
    // 迁移必须原地保留真实历史数据，不只是提升 user_version。
    let kept: String = reading(&active)?.query_row("SELECT path FROM proton_imports", [], |row| row.get(0))?;
    assert_eq!(kept, "/fixture/legacy-proton");
    Ok(())
}
