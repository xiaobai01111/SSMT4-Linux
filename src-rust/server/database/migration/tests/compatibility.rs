//! 使用冻结迁移验证历史前缀、正式建库与故障恢复，不访问用户目录。
//! 用临时数据库验证已有嵌入迁移记录，避免改变真实安装的数据。

mod backup_candidates;
mod remote_workspaces;

use super::{BASE, BROKEN_SQL, EXTEND, head};
use crate::server::config::DATABASE_FILE;
use crate::server::database::migration::{
    Catalog, Connection, DatabaseResult, Runner, apply_catalog, catalog, guarded, run_scripts, snapshot,
};
use rusqlite::OpenFlags;
use std::{
    fs,
    path::{Path, PathBuf},
};

const LAUNCHER: (&str, &str) = ("V1__launcher.sql", include_str!("../../../../databases/baselines/V1__launcher.sql"));
const RESOURCE_INDEX: (&str, &str) = ("V2__resource_index.sql", "CREATE INDEX game_resource_by_version ON game_resources(config_version);");

pub(super) fn seed(db: &mut Connection, runner: &Runner, version: i32) -> DatabaseResult<()> {
    // 旧前缀也使用外键校验，避免测试生成实际发行版不会接受的库。
    db.pragma_update(None, "foreign_keys", true)?;
    let files = runner.get_migrations();
    let end = files.partition_point(|item| item.version() <= version);
    let prefix = Runner::new(&files[..end]).set_grouped(true);
    // 前缀后留有不同的终态 SQL；只运行指定历史，不能让夹具提前达到目标结构。
    // 用实际文件和 Refinery 运行前缀，不手写历史校验和。
    guarded(
        db,
        |tx| run_scripts(tx, &prefix),
        |tx, _| {
            // 写入版本头的时点与真实迁移一致，否则测试会误入损坏历史分支。
            tx.pragma_update(None, "user_version", version)?;
            Ok(())
        },
    )?;
    Ok(())
}

fn seeded_memory(runner: &Runner, version: i32) -> DatabaseResult<Connection> {
    let mut db = Connection::open_in_memory()?;
    seed(&mut db, runner, version)?;
    Ok(db)
}

fn published_backups(parent: &Path) -> DatabaseResult<Vec<PathBuf>> {
    let mut backups = Vec::new();
    for entry in fs::read_dir(parent)? {
        let entry = entry?;
        if entry.file_name().to_string_lossy().starts_with("ssmt4-before-migration-") {
            backups.push(entry.path().join(DATABASE_FILE));
        }
    }
    Ok(backups)
}

fn saved_backup(parent: &Path) -> DatabaseResult<PathBuf> {
    let mut backups = published_backups(parent)?;
    assert_eq!(backups.len(), 1);
    Ok(backups.pop().unwrap())
}

fn defaults(db: &Connection) -> rusqlite::Result<(i64, i64)> {
    db.query_row(
        "SELECT (SELECT revision FROM download_history_state WHERE singleton=1),
                         (SELECT enabled FROM migoto_global WHERE id=1)",
        [],
        |r| r.try_into(),
    )
}

#[test]
fn embedded_routes_match_the_published_structure_and_defaults() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let fresh = snapshot::reference(catalog.fresh().get_migrations())?;
    let expected_defaults = defaults(&fresh)?;
    for route in &catalog.routes {
        let db = snapshot::reference(route.get_migrations())?;
        // 发布可新增候选基线；每条升级路径必须实际重放并命中建库定义。
        catalog.verify(&db, catalog.target)?;
        assert_eq!(defaults(&db)?, expected_defaults);
    }
    for pair in catalog.routes.windows(2) {
        // 在新锚点版本处比较，避免后续 SQL 偶然抹掉候选基线的差别。
        let prior = pair[0].get_migrations();
        let anchor = &pair[1].get_migrations()[..1];
        let version = anchor[0].version();
        let end = prior.partition_point(|item| item.version() <= version);
        // 两份参照从各自的发布文件产生，不能靠替换版本号互相冒充。
        let before = snapshot::reference(&prior[..end])?;
        let clean = snapshot::reference(anchor)?;
        catalog.verify(&before, version)?;
        assert_eq!(defaults(&before)?, defaults(&clean)?);
    }
    Ok(())
}

const IMPORT: &str = "SELECT path FROM proton_imports";

fn wal_without_checkpoint(db: &Connection) -> DatabaseResult<()> {
    // 写连接保持打开且不自动检查点，使备份必须读取已经提交的 WAL。
    let journal: String = db.query_row("PRAGMA journal_mode=WAL", [], crate::server::database::first_column)?;
    assert_eq!(journal, "wal");
    db.pragma_update(None, "wal_autocheckpoint", 0)?;
    Ok(())
}

#[test]
fn launcher_upgrade_and_wal_backup_preserve_the_commit() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db.sqlite3");
    let catalog = Catalog::new(&[LAUNCHER], (&[RESOURCE_INDEX], &[]), "生产")?;
    let mut old = Connection::open(&path)?;
    seed(&mut old, catalog.fresh(), 1)?;
    wal_without_checkpoint(&old)?;
    old.execute_batch(
        "INSERT INTO proton_imports VALUES('/用户工具');
        INSERT INTO game_resources VALUES ('demo','Demo','Game',9007199254740993,'','', '', '[]','','','');",
    )?;
    assert!(path.with_extension("sqlite3-wal").metadata()?.len() > 32);

    let mut upgraded = Connection::open(&path)?;
    upgraded.pragma_update(None, "foreign_keys", true)?;
    apply_catalog(&mut upgraded, &catalog, (Some(&path), true))?;
    // 再次打开当前库，确保备份不是每次打开数据库都会生成。
    apply_catalog(&mut upgraded, &catalog, (Some(&path), true))?;
    assert_eq!(head(&upgraded)?, catalog.target);
    // 追加迁移不改变基线初次创建的默认值。
    assert_eq!(defaults(&upgraded)?, (0, 0));
    let sql = "SELECT config_version FROM game_resources";
    let revision: i64 = upgraded.query_row(sql, [], |r| r.get(0))?;
    assert_eq!(revision, 9_007_199_254_740_993);
    // 不仅当前库有提交，直接打开备份也必须读到旧状态及还在 WAL 中的导入。
    let archived = Connection::open(saved_backup(dir.path())?)?;
    for db in [&upgraded, &archived] {
        assert_eq!(db.query_row(IMPORT, [], |r| r.get::<_, String>(0))?, "/用户工具");
    }
    assert_eq!(head(&archived)?, 1);
    Ok(())
}

#[test]
fn remote_jobs_without_workspace_settle_once_without_claiming_a_directory() -> DatabaseResult<()> {
    // V5 没有保存渲染模式，迁移时不能将下载任务补记到当前默认工作区。
    let catalog = catalog::active()?;
    let mut db = seeded_memory(catalog.fresh(), 5)?;
    db.execute_batch(
        "INSERT INTO remote_mod_jobs VALUES
          (31,'game',7,'nexus',11,1,'a','queued'),
          (32,'game',7,'nexus',11,2,'b','downloading'),
          (33,'game',7,'nexus',11,3,'c','publishing'),
          (34,'game',7,'nexus',11,4,'d','cancelling');
         INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total)
          VALUES(33,'publishing','',100,100,12,12);",
    )?;
    // 模拟升级后再次启动，检查历史回执和字节统计没有重复结算。
    for _ in 0..2 {
        apply_catalog(&mut db, catalog, (None, true))?;
        let count = |sql| db.query_row(sql, [], |row| row.get::<_, i64>(0));
        assert_eq!(count("SELECT count(*) FROM remote_mod_jobs")?, 0);
        assert_eq!(count("SELECT count(*) FROM visible_install_history")?, 4);
        assert_eq!(count("SELECT count(*) FROM install_history WHERE phase='failed' AND error IS NOT NULL")?, 3);
        assert_eq!(count("SELECT count(*) FROM install_history WHERE job_id=34 AND phase='cancelled' AND error IS NULL")?, 1);
        // 升级前已进入发布阶段的附件，下载历史仍应保留最后一次采样的字节数。
        assert_eq!(count("SELECT total_bytes FROM install_history WHERE job_id=33 AND release_id='game:7:nexus:11:3'")?, 12);
        assert_eq!(count("SELECT count(*) FROM task_stages WHERE job_id=33 AND phase='failed'")?, 1);
    }
    Ok(())
}

#[test]
fn launcher_upgrade_keeps_receipts_and_does_not_replay_triggers() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = seeded_memory(catalog.fresh(), 1)?;
    // 隐藏一条仍可读的终态；原样保留可见集合、重试关系及安装证明。
    db.execute_batch(
        "INSERT INTO install_history VALUES (8,'dxvk','old','failed','旧结果',7,'断流');
        INSERT INTO install_history VALUES (9,'dxvk','old','complete','重试结果',9,NULL);
        DELETE FROM visible_install_history WHERE job_id=8;
        INSERT INTO component_job_retries VALUES (8,9);
        UPDATE download_history_state SET revision=19;
        UPDATE migoto_global SET enabled=1;
        INSERT INTO game_installations
        (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
        VALUES('demo',42,'Demo','prod','main','1','C:/Portal/Launcher.exe',lower(hex(zeroblob(32))));
        INSERT INTO game_installation_proofs VALUES(42);",
    )?;
    apply_catalog(&mut db, catalog, (None, true))?;
    assert_eq!(head(&db)?, catalog.target);
    // 回执、任务阶段和重试都是业务数据，不能只比较终态表行数。
    let (visible, stages, retry, proofs, entry): (String, i64, i64, i64, String) = db.query_row(
        "SELECT
        (SELECT group_concat(job_id) FROM visible_install_history),
        (SELECT count(*) FROM task_stages),
        (SELECT retry_job FROM component_job_retries WHERE failed_job=8),
        (SELECT count(*) FROM game_installation_proofs WHERE job_id=42),
        (SELECT entry FROM game_installations WHERE job_id=42)",
        [],
        |r| r.try_into(),
    )?;
    // 受管启动器的 C: 路由也须原样保留，不能把已装版本自动转换为外部游戏。
    let imported: i64 = db.query_row("SELECT count(*) FROM game_directory_imports", [], |r| r.get(0))?;
    assert_eq!(imported, 0);
    assert_eq!(entry, "C:/Portal/Launcher.exe");
    assert_eq!((visible.as_str(), stages, retry, proofs), ("9", 2, 9, 1));
    assert_eq!(defaults(&db)?, (19, 1));
    Ok(())
}

#[test]
fn upgrading_existing_external_binding_does_not_authorize_an_update() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = seeded_memory(catalog.fresh(), 2)?;
    // V2 的手动入口和目录身份在升级后仍有效；不能据此生成确认令牌或猜测版本。
    db.execute_batch(
        "INSERT INTO game_directory_imports(game_id,job_id,folder,root,root_id,channel,entry,workspace_token)
         VALUES('demo',42,'Demo','/外盘/我的游戏',zeroblob(32),'cn','手动入口.exe',lower(hex(zeroblob(16))))",
    )?;
    apply_catalog(&mut db, catalog, (None, true))?;
    let identity: Vec<u8> = db.query_row("SELECT root_id FROM game_directory_imports WHERE job_id=42", [], |row| row.get(0))?;
    assert_eq!(identity, [0u8; 32]);
    let (job, root, entry, updates): (i64, String, String, i64) = db.query_row(
        "SELECT job_id,root,entry,(SELECT count(*) FROM game_directory_updates) FROM game_directory_imports WHERE game_id='demo'",
        [],
        |row| row.try_into(),
    )?;
    assert_eq!((job, root.as_str(), entry.as_str(), updates), (42, "/外盘/我的游戏", "手动入口.exe", 0));
    Ok(())
}

#[test]
// V3 已存业务值早于恢复令牌；升级不得把无来源的数据解释成已核准恢复。
fn upgrading_existing_v3_values_does_not_invent_recovery_proof() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = seeded_memory(catalog.reference_route(3), 3)?;
    db.execute_batch("INSERT INTO proton_imports VALUES('/原有工具')")?;
    apply_catalog(&mut db, catalog, (None, true))?;
    let observed: (String, Option<String>) =
        db.query_row("SELECT path,(SELECT token FROM metadata_recovery_commit WHERE singleton=1) FROM proton_imports", [], |row| {
            row.try_into()
        })?;
    assert_eq!(observed, ("/原有工具".into(), None));
    Ok(())
}

#[test]
fn latest_baseline_is_fresh_only_and_runs_later_migrations() -> DatabaseResult<()> {
    // 与 ALTER 生成的定义相同，但通过独立基线直接建出最终表。
    let anchor = (
        "V2__anchor.sql",
        "CREATE TABLE sample (id INTEGER PRIMARY KEY, value TEXT NOT NULL UNIQUE, note TEXT NOT NULL DEFAULT '');
        CREATE INDEX sample_note ON sample(note);",
    );
    let later = (
        // 此种子在候选基线之后，因此不能被已完成 V2 的新库漏掉。
        "V3__defaults.sql",
        "CREATE TABLE settings(value INTEGER); INSERT INTO settings VALUES(42);",
    );
    let catalog = Catalog::new(&[BASE, anchor], (&[EXTEND, later], &[]), "生产")?;
    let mut fresh = Connection::open_in_memory()?;
    let mut existing = Connection::open_in_memory()?;
    seed(&mut existing, catalog.reference_route(1), 1)?;
    // 已有数据的 V1 库跟随原路径，不能被新基线覆盖。
    existing.execute_batch("INSERT INTO sample(value) VALUES ('kept')")?;
    for (db, expected) in [(&mut fresh, "anchor"), (&mut existing, "sample")] {
        apply_catalog(db, &catalog, (None, true))?;
        let first = "SELECT name FROM refinery_schema_history ORDER BY version LIMIT 1";
        assert_eq!(db.query_row(first, [], |r| r.get::<_, String>(0))?, expected);
        assert_eq!(db.query_row("SELECT value FROM settings", [], |r| r.get::<_, i64>(0))?, 42);
    }
    let row: (String, String) = existing.query_row("SELECT value,note FROM sample", [], |r| r.try_into())?;
    assert_eq!(row, ("kept".into(), String::new()));
    Ok(())
}

#[test]
fn failed_migration_keeps_live_data_and_verified_backup_then_can_retry() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db.sqlite3");
    let broken = ("V3__broken.sql", BROKEN_SQL);
    let catalog = Catalog::new(&[BASE], (&[EXTEND, broken], &[]), "生产")?;
    // 前一条 ALTER 会成功，随后失败才能验证回滚覆盖整个迁移批次。
    let mut live = Connection::open(&path)?;
    seed(&mut live, catalog.reference_route(1), 1)?;
    live.execute_batch("INSERT INTO sample(value) VALUES ('kept')")?;
    let error = apply_catalog(&mut live, &catalog, (Some(&path), true)).unwrap_err();
    assert!(error.to_string().contains("原库保留"));
    let archived = Connection::open(saved_backup(dir.path())?)?;
    // 两份库都可单独读回，断言不是回滚后误用了同一个连接。
    for db in [&live, &archived] {
        // 版本未变还不够：检查成功执行过但未提交的 DDL 确实撤销。
        assert_eq!(head(db)?, 1);
        let missing_column = db.prepare("SELECT note FROM sample").is_err();
        assert!(missing_column);
        assert_eq!(db.query_row("SELECT value FROM sample", [], |r| r.get::<_, String>(0))?, "kept");
    }
    let repaired = Catalog::new(&[BASE], (&[EXTEND], &[]), "生产")?;
    // 重试使用正常发布路径，不能通过删除失败版本的记录继续。
    apply_catalog(&mut live, &repaired, (Some(&path), true))?;
    assert_eq!(head(&live)?, 2);
    Ok(())
}

#[test]
fn busy_final_commit_keeps_verified_v1_point_and_original_rows() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join(DATABASE_FILE);
    let catalog = catalog::active()?;
    let mut writer = Connection::open(&path)?;
    seed(&mut writer, catalog.reference_route(1), 1)?;
    writer.execute_batch("PRAGMA journal_mode=DELETE; INSERT INTO proton_imports VALUES ('before-upgrade')")?;
    writer.busy_timeout(std::time::Duration::ZERO)?;
    // DELETE 模式下读者不阻止开始写事务，但可以阻止提交升级。
    let mut reader = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let read_lock = reader.transaction()?;
    assert_eq!(head(&read_lock)?, 1);
    let error = apply_catalog(&mut writer, catalog, (Some(&path), false)).unwrap_err();
    assert!(error.to_string().contains("提交数据库事务"), "{error}");
    let released = read_lock.rollback();
    released?;
    let backup = Connection::open_with_flags(saved_backup(dir.path())?, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    for db in [&writer, &backup] {
        assert_eq!(head(db)?, 1);
        catalog.verify(db, 1)?;
        let path: String = db.query_row(IMPORT, [], |row| row.get(0))?;
        assert_eq!(path, "before-upgrade");
    }
    Ok(())
}

#[test]
fn interrupted_uncommitted_migration_releases_lock_and_restarts() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db.sqlite3");
    let catalog = Catalog::new(&[BASE], (&[EXTEND], &[]), "生产")?;
    let mut live = Connection::open(&path)?;
    seed(&mut live, catalog.reference_route(1), 1)?;
    live.execute_batch("INSERT INTO sample(value) VALUES ('kept')")?;
    // 模拟在脚本与写入历史之后、提交之前中断；第二连接必须等到释放写锁。
    let interrupted = live.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    run_scripts(&interrupted, catalog.fresh())?;
    let mut next = Connection::open(&path)?;
    // 零等待把真实占锁转化为确定错误，不依赖调度或固定 sleep。
    next.busy_timeout(std::time::Duration::ZERO)?;
    let blocked = apply_catalog(&mut next, &catalog, (None, true)).unwrap_err();
    let sqlite = std::error::Error::source(&blocked).and_then(|error| error.downcast_ref::<rusqlite::Error>());
    assert_eq!(sqlite.and_then(rusqlite::Error::sqlite_error_code), Some(rusqlite::ErrorCode::DatabaseBusy));
    drop(interrupted);
    // 连接放弃未提交事务后，并发者仍见到旧版本，再完整迁移一次。
    assert_eq!(head(&next)?, 1);
    let missing_column = next.prepare("SELECT note FROM sample").is_err();
    assert!(missing_column);
    apply_catalog(&mut next, &catalog, (Some(&path), true))?;
    assert_eq!(head(&next)?, 2);
    assert_eq!(next.query_row("SELECT value FROM sample", [], |r| r.get::<_, String>(0))?, "kept");
    Ok(())
}

#[test]
fn component_upgrade_preserves_provider_history_and_retry_receipts() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = seeded_memory(catalog.fresh(), 8)?;
    // 既有用户已记录这个迁移的名称和校验和。
    let applied: (String, String) =
        db.query_row("SELECT name,checksum FROM refinery_schema_history WHERE version=8", [], |row| row.try_into())?;
    assert_eq!(applied, ("remote_mod_provider_keys".into(), "3027995713763535415".into()));
    db.execute_batch(
        "INSERT INTO install_history VALUES(101,'proton','fixture','failed','old',NULL,NULL),
                                           (102,'proton','fixture','complete','old',NULL,NULL);
         INSERT INTO component_job_retries VALUES(101,102);
         DELETE FROM visible_install_history WHERE job_id=101;
         INSERT INTO remote_mod_jobs VALUES(103,'fixture',102,'workspace','sample-provider',1,2,'sample','queued');",
    )?;
    let before: i64 = db.query_row("SELECT count(*) FROM task_stages", [], |row| row.get(0))?;
    // 升级通过正式前缀校验，已应用 SQL 的差异会在进入迁移前失败。
    apply_catalog(&mut db, catalog, (None, false))?;
    let after: i64 = db.query_row("SELECT count(*) FROM task_stages", [], |row| row.get(0))?;
    assert_eq!(before, after, "旧结算不能被重新执行");
    assert_component_history(&db)?;
    db.execute_batch("INSERT INTO install_history VALUES(104,'sample-stack','fixture','complete','new',NULL,NULL)")?;
    db.query_row("SELECT 1 FROM visible_install_history WHERE job_id=104", [], |_| Ok(()))?;
    Ok(())
}

// 旧任务在升级后继续参与重试和可见集合，提供者键也要留在原任务上。
fn assert_component_history(db: &Connection) -> DatabaseResult<()> {
    db.query_row("SELECT 1 FROM component_job_retries WHERE failed_job=101 AND retry_job=102", [], |_| Ok(()))?;
    let result: String = db.query_row("SELECT group_concat(job_id) FROM visible_install_history", [], |row| row.get(0))?;
    assert_eq!(result, "102");
    db.query_row("SELECT 1 FROM remote_mod_jobs WHERE job_id=103 AND provider='sample-provider' AND phase='queued'", [], |_| Ok(()))?;
    let violations: i64 = db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get(0))?;
    assert_eq!(violations, 0);
    Ok(())
}
