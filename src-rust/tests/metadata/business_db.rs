//! SQLite 快照、兼容迁移及原件保全均通过真实助手和临时 HOME 验证。

use super::{Home, Result};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[path = "business_db/merge_consent.rs"]
mod merge_consent;
#[path = "business_db/recovery_receipts.rs"]
mod recovery_receipts;

pub(super) fn db(home: &Home) -> PathBuf {
    home.root().join("config/ssmt4.sqlite3")
}

pub(super) fn row<'a>(report: &'a Value, kind: &str, key: &str) -> &'a Value {
    report["items"].as_array().unwrap().iter().find(|row| row["kind"] == kind && row["key"] == key).expect("缺少预期的现场记录")
}

pub(super) fn close_fixture(conn: Connection) -> Result {
    // 不依赖 Drop：显式关库使发布端无活动连接，测试遇到 SQLite 关闭错误会失败。
    let closed = conn.close();
    closed.map_err(|(_, error)| error.into())
}

fn initialized() -> Result<Home> {
    let home = Home::new()?;
    // 先经真实启动建立可信头，之后的 SQL 都模拟绕过写者的外部变化。
    home.ok(&[], None)?;
    Ok(home)
}

fn assert_unchanged(path: &Path, expected: &[u8]) -> Result {
    let actual = fs::read(path)?;
    assert_eq!(actual, expected);
    Ok(())
}

#[test]
// 写事务与读取助手是不同进程，不能复用一个连接制造“未提交可见”的假象。
fn committed_wal_and_rolled_back_rows_have_distinct_projections() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let mut live = Connection::open(&path)?;
    // 不 checkpoint；扫描必须读取 SQLite 已提交快照，不能只检查主库字节。
    live.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
                        INSERT INTO proton_imports VALUES('/fixture/visible')",
    )?;
    let before = fs::read(&path)?;
    assert!(path.with_extension("sqlite3-wal").metadata()?.len() > 32);
    let tx = live.transaction()?;
    let pending = tx.execute("INSERT INTO proton_imports VALUES('/fixture/not-committed')", [])?;
    assert_eq!(pending, 1);
    let report = h.check()?;
    assert_eq!(row(&report, "proton_imports", "/fixture/visible")["state"], "added");
    assert!(!report.to_string().contains("not-committed"));
    assert_unchanged(&path, &before)?;
    // 释放写者后再次从业务连接检查，区分“扫描看不到未提交记录”和“记录最终已撤销”。
    let reverted = tx.rollback();
    reverted?;
    // 回滚后仍查询同一个数据库，不能把移走 WAL 或换库误当成事务隔离。
    let query = "SELECT EXISTS(SELECT 1 FROM proton_imports WHERE path='/fixture/not-committed')";
    let remains: bool = live.query_row(query, [], |row| row.get(0))?;
    assert!(!remains);
    Ok(())
}

fn install_legacy(path: &Path) -> Result {
    let legacy = Connection::open(path)?;
    // 与首发 launcher 同为 V1，不能仅凭版本号把退役库误认为当前库。
    let seeded = legacy.execute_batch(
        "CREATE TABLE refinery_schema_history(version INTEGER PRIMARY KEY,name TEXT,applied_on TEXT,checksum TEXT);
         INSERT INTO refinery_schema_history VALUES(1,'baseline','2024-01-01T00:00:00Z','0');
         PRAGMA user_version=1;
         CREATE TABLE proton_imports(path TEXT PRIMARY KEY NOT NULL) STRICT;
         INSERT INTO proton_imports VALUES('/fixture/legacy')",
    );
    seeded?;
    close_fixture(legacy)
}

#[test]
fn legacy_database_requires_manual_rebuild_and_has_no_restore_action() -> Result {
    let h = initialized()?;
    let path = db(&h);
    fs::remove_file(&path)?;
    install_legacy(&path)?;
    let bytes = fs::read(&path)?;
    // 即使已有可信元数据，也不允许把备份还原到旧业务库之上。
    let report = h.check()?;
    let schema = row(&report, "database", "schema");
    assert_eq!(schema["state"], "unavailable");
    assert_eq!(schema["actions"], json!([]));
    assert!(schema["reason"].as_str().is_some_and(|reason| reason.contains("手动重建")));
    assert_unchanged(&path, &bytes)
}

fn choose_schema_rebuild(home: &Home, original: &[u8], key: &str) -> Result {
    let report = home.check()?;
    let schema = row(&report, "database", "schema");
    // 报告必须能授权替换，且只读核验不能抢先写入这份原件。
    assert_eq!(schema["actions"], json!([]));
    assert_unchanged(&db(home), original)?;
    let items = report["rebuild"]["items"].as_array().expect("缺少专用数据库预览");
    let id = items.iter().find(|item| item["key"] == key).and_then(|item| item["id"].as_str()).expect("可读登记没有选择 ID");
    home.ok(&["ui-metadata", "rebuild"], Some(&json!({"reportId":report["reportId"],"items":[id]})))?;
    Ok(())
}

fn preserved_original(path: &Path) -> Result<PathBuf> {
    // 遍历失败须让测试报错，不能读到别的目录就认作预期的原件。
    let entries = fs::read_dir(path.parent().unwrap())?.collect::<std::io::Result<Vec<_>>>()?;
    Ok(entries.into_iter().map(|entry| entry.path().join("original/ssmt4.sqlite3")).find(|path| path.is_file()).expect("缺少原件"))
}

#[test]
fn rejects_unpublished_schema_and_preserves_the_altered_original() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let bad = Connection::open(&path)?;
    // 一张表的列不兼容时，另一张结构仍合法的表保留可读记录。
    bad.execute_batch(
        "ALTER TABLE game_launch_profiles RENAME TO outside_format;
                       CREATE TABLE game_launch_profiles(game_id TEXT PRIMARY KEY) STRICT;
                       INSERT INTO proton_imports VALUES('/fixture/still-readable')",
    )?;
    close_fixture(bad)?;
    let before = fs::read(&path)?;
    choose_schema_rebuild(&h, &before, "/fixture/still-readable")?;
    h.ok(&["ui-metadata", "apply"], None)?;
    // 修复应用当前结构；不能把旧 DDL 连同读得出的个人数据一起装回。
    let new = Connection::open(&path)?;
    assert_eq!(new.query_row("SELECT path FROM proton_imports", [], |r| r.get::<_, String>(0))?, "/fixture/still-readable");
    assert_eq!(new.query_row("SELECT count(*) FROM game_launch_profiles WHERE profile='{}'", [], |r| r.get::<_, i64>(0))?, 0);
    let saved = preserved_original(&path)?;
    // 完整原件留在原卷，未读出的表仍有离线诊断来源。
    assert_unchanged(&saved, &before)?;
    Ok(())
}

#[test]
fn damaged_database_with_a_paused_task_refuses_replacement() -> Result {
    let h = initialized()?;
    let path = db(&h);
    let original = Connection::open(&path)?;
    // 使用完整父任务字段；仅改个人设置表的定义，不触及任务表或行。
    let directory = [1u8; 16];
    let task = json!({
        "id":42,"game_id":"fixture","folder":"Fixture","revision":"0".repeat(64),
        "selection":{"channel":"cn","quality":"standard","version":"1.0"},
        "phase":"paused","directory":directory,"transfer_count":0,"received":0,"settled":false
    })
    .to_string();
    let inserted = original.execute("INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(42,'game',?1,123)", [&task])?;
    assert_eq!(inserted, 1);
    original.execute_batch("ALTER TABLE game_launch_profiles RENAME TO outside_format")?;
    close_fixture(original)?;
    let before = fs::read(&path)?;

    let report = h.check()?;
    assert!(report["rebuild"]["blocker"].as_str().is_some_and(|why| why.contains("download_tasks")));
    let id = &row(&report, "database", "schema")["id"];
    let plan = json!({"reportId":report["reportId"],"items":[{"id":id,"action":"restore"}]});
    assert!(!h.run(&["ui-metadata", "plan"], Some(&plan))?.status.success());
    let confirm = json!({"reportId":report["reportId"],"items":[]});
    assert!(!h.run(&["ui-metadata", "rebuild"], Some(&confirm))?.status.success());
    // 在预览阶段即说明暂停原因，不进入不可取消的发布阶段。
    assert_unchanged(&path, &before)?;
    let original = Connection::open(&path)?;
    let sql = "SELECT record,updated_ns FROM download_tasks WHERE job_id=42 AND kind='game'";
    let saved: (String, i64) = original.query_row(sql, [], |r| r.try_into())?;
    assert_eq!(saved, (task, 123));
    assert_eq!(h.check()?["pending"], false);
    Ok(())
}

#[test]
fn empty_shell_reset_and_unreadable_original_can_be_preserved() -> Result {
    // 三种磁盘形状共用同一用户行为：确认前不写库，发布后可读且保留旧字节。
    ["shell", "reset", "unreadable"].into_iter().try_for_each(preserve_shape)
}

fn preserve_shape(mode: &str) -> Result {
    let h = Home::new()?;
    h.ok(&["storage-bootstrap"], None)?;
    let path = db(&h);
    let pristine = fs::read(&path)?;
    let live = Connection::open(&path)?;
    let seeded = live.execute("INSERT INTO game_launch_profiles VALUES('recoverable','{\"info\":{\"name\":\"preserved\"}}')", [])?;
    assert_eq!(seeded, 1);
    close_fixture(live)?;
    h.ok(&[], None)?;
    // 复用正常迁移生成的完整空库，区分逻辑重置和缺少 SQLite 文件头。
    let bytes = match mode {
        "shell" => &[][..],
        "reset" => pristine.as_slice(),
        _ => b"damaged SQLite header",
    };
    let damaged = fs::write(&path, bytes);
    damaged?;
    choose_schema_rebuild(&h, bytes, "recoverable")?;
    let finished = h.json(&["ui-metadata", "apply"])?;
    assert_eq!(finished["pending"], false, "{mode}: {finished}");
    let new = Connection::open(&path)?;
    let name: String = new.query_row("SELECT json_extract(profile,'$.info.name') FROM game_launch_profiles", [], |r| r.get(0))?;
    assert_eq!(name, "preserved");
    // 分别查替换库的业务值和旧原件，避免把“从未发布”误当保全成功。
    assert_unchanged(&preserved_original(&path)?, bytes)
}
