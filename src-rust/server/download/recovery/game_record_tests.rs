//! SQL 父任务、旧版日志与独立下载可共用一份缓存；测试只使用独立临时目录。
//! 这些用例只重建恢复索引，不启动网络工人或安装服务。

use super::{
    tests::{assert_file_bytes, write_fixture},
    *,
};
use crate::server::{
    database::{Database, DatabaseResult},
    filesystem::FileMark,
};
use rusqlite::{Connection, params};
use serde_json::json;
use std::{
    fs,
    path::{Path, PathBuf},
};

type Test = Result<(), Box<dyn std::error::Error>>;

fn database(root: &Path) -> DatabaseResult<Database> {
    Database::open_at(&root.join("fixture.sqlite3"))
}

// 哨兵内容无法解析；成功归档只跳过解读，不授予启动扫描删文件的权限。
fn malformed_nested(parent: &Path) -> io::Result<PathBuf> {
    let dir = parent.join("transfers/0");
    fs::create_dir_all(&dir)?;
    let leaf = dir.join("transfer.json");
    write_fixture(&leaf, b"unowned")?;
    Ok(leaf)
}

// 回执由测试显式提交，用来分离目录、当前阶段、归档标记和历史四类证据。
fn success(db: &Connection, id: i64, game: &str) -> rusqlite::Result<()> {
    let sql = "INSERT INTO install_history(job_id,kind,release_id,display_name,phase,total_bytes)
        VALUES(?1,'game',?2,'Legacy','complete',9)";
    let inserted = db.execute(sql, params![id, game])?;
    assert_eq!(inserted, 1);
    Ok(())
}

#[test]
fn game_migration_requires_settlement_after_terminal_phase() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let id = cache::allocate(root)?;
    let (path, dir) = cache::open_task(root, id)?;
    let database = database(root)?;
    let db = database.read_connection()?;
    let directory = object_identity(&dir)?;
    // 旧搬迁日志只证明终态，不能用于重新授予访问目录的权限。
    cache::write_json(&path, "game.json", &json!({"id":id,"phase":"complete"}))?;
    check_moving_targets(root, Some(db), |_| true)?;
    for phase in ["complete", "failed", "cancelled"] {
        // 即便阶段字符串已经终止，尚未结算的行仍可能在补交成功登记。
        let task = (id, &dir);
        let mut job = json!({"id":id,"phase":phase,"directory":directory,"settled":false});
        task_record::save(db, task, &job)?;
        let denied = check_moving_targets(root, Some(db), |_| true);
        assert!(denied.is_err(), "{phase}");
        job["settled"] = json!(true);
        task_record::save(db, task, &job)?;
        check_moving_targets(root, Some(db), |_| true)?;
    }
    Ok(())
}

#[test]
fn completed_legacy_children_do_not_block_ordinary_download_recovery() -> Test {
    // 同一缓存根内保留普通任务，确认旧版处理只跳过自己的私有成员。
    let tmp = tempfile::tempdir()?;
    let initial = super::tests::new_cache(tmp.path())?;
    let root = tmp.path().join("cache");
    let target = Target::anchor(&tmp.path().join("payload"))?;
    let spec = DownloadSpec::new("https://example.test/package", target.path());
    let ordinary = initial.reserve(&target, &spec, None)?;
    let id = cache::allocate(&root)?;
    let (path, directory) = cache::open_task(&root, id)?;
    let record = json!({"id":id,"game_id":"legacy","folder":"Legacy",
        "phase":"publishing","directory":object_identity(&directory)?,"total":9});
    cache::write_json(&path, "game.json", &record)?;
    let malformed = malformed_nested(&path)?;
    let database = database(tmp.path())?;
    let journal = TransferJournal::with_database(root, Some(tmp.path().join("fixture.sqlite3")));
    // 旧日志本身不证明成功；损坏的活动成员保持原恢复检查。
    assert!(journal.recover().is_err());
    let db = database.read_connection()?;
    success(db, id, "legacy")?;
    assert_eq!(journal.recover()?[0].key.task, ordinary);
    assert_imported_member_is_skipped((db, &journal), ordinary, (&directory, &record, &path, id))?;
    assert_file_bytes(malformed, b"unowned")?;
    Ok(())
}

fn assert_imported_member_is_skipped(
    (db, journal): (&Connection, &TransferJournal),
    ordinary: TaskId,
    (directory, record, path, id): (&fs::File, &serde_json::Value, &Path, i64),
) -> Test {
    // 新任务不能靠遗留文件糊过验证；真正导入的旧任务才继续接受旧成功历史。
    task_record::save(db, (id, directory), record)?;
    assert!(journal.recover().is_err());
    let old = fs::File::open(path.join("game.json"))?;
    let stamp = serde_json::to_string(&FileMark::capture(&old)?)?;
    let sql = "UPDATE download_tasks SET legacy_mark=?2 WHERE job_id=?1 AND kind='game'";
    let updated = db.execute(sql, params![id, stamp])?;
    assert_eq!(updated, 1);
    // 模拟导入已经解绑旧文件；回放不能被迫回读已清理的日志。
    cache::remove_file(path, "game.json")?;
    let recovered = journal.recover()?;
    assert_eq!(recovered.len(), 1);
    assert_eq!(recovered[0].key.task, ordinary);
    Ok(())
}

#[test]
// 缓存换绑后保留同名坏叶，以确保失败确实来自恢复校验而非目录缺失。
fn archive_skips_members_only_after_matching_history_on_the_same_directory() -> Test {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let id = cache::allocate(root)?;
    let (task, dir) = cache::open_task(root, id)?;
    let leaf = malformed_nested(&task)?;
    let database = database(root)?;
    let archive_path = root.join("fixture.sqlite3");
    let db = database.read_connection()?;
    let record = json!({"id":id,"game_id":"fixture","phase":"publishing",
        "directory":object_identity(&dir)?,"settled":false});
    task_record::save(db, (id, &dir), &record)?;
    let inserted = db.execute("INSERT INTO game_retirements(job_id,done) VALUES(?1,1)", [id])?;
    assert_eq!(inserted, 1);

    // 快照可以早于成功历史持久化；单独存在时不允许跳过活跃成员。
    let scan = || Index::scan(root, Some(&archive_path));
    assert!(scan().is_err());
    success(db, id, "other")?;
    assert!(scan().is_err());
    let sql = "UPDATE install_history SET release_id='fixture' WHERE job_id=?1";
    let changed = db.execute(sql, [id])?;
    assert_eq!(changed, 1);
    // 父状态可能尚未结算，但确认成功后不再解读坏叶或重建成员索引。
    let (index, records) = scan()?;
    assert!(index.slots.is_empty() && index.fresh.is_empty() && records.is_empty());
    assert_file_bytes(leaf, b"unowned")?;
    // 复用原父号的目录不能借原卷的归档证明绕过检查。
    let renamed = fs::rename(&task, root.join("retained"));
    renamed?;
    malformed_nested(&task)?;
    assert!(scan().is_err());
    Ok(())
}
