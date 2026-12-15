//! V6 以后，队列中已有的工作区是冻结的任务身份。升级不能触发重试、结算或重分配。
use super::{Connection, DatabaseResult, OpenFlags, apply_catalog, catalog, head, run_scripts, saved_backup, seed};
use crate::server::{database::first_column, game_install::manifest::valid_id};
use rusqlite::{ErrorCode, TransactionBehavior};

// 同一附件在不同工作区允许同时排队。还要保留其它未结算阶段和发布前的字节采样。
const ACTIVE: &str = "
    INSERT INTO remote_mod_jobs VALUES
      (31,'game',7,'dx11','nexus',11,1,'附件','queued'),
      (32,'game',7,'dx12','nexus',11,1,'附件','downloading'),
      (33,'game',7,'dx12','gamebanana',2,3,'包','publishing'),
      (34,'game',7,'dx11','gamebanana',2,4,'包','cancelling');
    INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total)
      VALUES(33,'publishing','',100,100,12,12);";

// 比对所有业务字段和另表采样，防止只核对行数时遗漏任务错位或阶段被重置。
fn queue(db: &Connection) -> rusqlite::Result<(String, i64, i64)> {
    db.query_row(
        "SELECT json_group_array(json_array(job_id,game,install_task,workspace,provider,item,file,name,phase)),
         (SELECT received FROM task_stages WHERE job_id=33 AND phase='publishing'),
         (SELECT count(*) FROM install_history)
         FROM (SELECT * FROM remote_mod_jobs ORDER BY job_id)",
        [],
        |row| row.try_into(),
    )
}

#[test]
fn interrupted_queue_rebuild_preserves_all_rows_and_backups() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("db.sqlite3");
    let catalog = catalog::active()?;
    let mut db = Connection::open(&path)?;
    seed(&mut db, catalog.reference_route(6), 6)?;
    db.execute_batch(ACTIVE)?;
    let before = queue(&db)?;
    // 在重建表并登记迁移之后中断。原约束、数据及历史必须同时恢复。
    let pending = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    run_scripts(&pending, catalog.reference_route(6))?;
    assert_eq!(queue(&pending)?, before);
    drop(pending);
    catalog.verify(&db, 6)?;
    assert_eq!(queue(&db)?, before);
    drop(db);

    // 进程重新连接后只允许成功迁移一次，备份仍必须是 V6 的完整快照。
    for _ in 0..2 {
        let mut next = Connection::open(&path)?;
        apply_catalog(&mut next, catalog, (Some(&path), true))?;
        assert_eq!(head(&next)?, catalog.target);
        assert_eq!(queue(&next)?, before);
    }
    let saved = Connection::open_with_flags(saved_backup(dir.path())?, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(head(&saved)?, 6);
    assert_eq!(queue(&saved)?, before);
    Ok(())
}

#[test]
fn fresh_queue_checks_identifier_shape_and_attachment_uniqueness() -> DatabaseResult<()> {
    let mut db = Connection::open_in_memory()?;
    apply_catalog(&mut db, catalog::active()?, (None, true))?;
    db.execute_batch(ACTIVE)?;
    // SQL 只校验标识符形状。声明中是否存在该键，仍由队列的 ModWorkspace 解码器决定。
    let insert = |key: &str| db.execute("INSERT INTO remote_mod_jobs VALUES(35,'game',7,?1,'nexus',11,1,'附件','queued')", [key]);
    for key in ["", "..", "a/b", "a\\b", "a:b", "a\0b", "a b", "A", "目录", &"x".repeat(97)] {
        assert!(!valid_id(key));
        assert_eq!(insert(key).unwrap_err().sqlite_error_code(), Some(ErrorCode::ConstraintViolation), "{key:?}");
    }
    // 这些名称虽符合通用字符集，却不能用于界面对象的工作区索引。
    for key in ["constructor", "__proto__", "prototype"] {
        assert_eq!(insert(key).unwrap_err().sqlite_error_code(), Some(ErrorCode::ConstraintViolation));
    }
    // 重复任务仍被拒绝。同一附件使用新的工作区标识符时可以登记到原队列中。
    assert_eq!(insert("dx11").unwrap_err().sqlite_error_code(), Some(ErrorCode::ConstraintViolation));
    let key = "a0-_".repeat(24);
    assert!(valid_id(&key));
    assert_eq!(insert(&key)?, 1);
    assert_eq!(db.query_row("SELECT workspace FROM remote_mod_jobs WHERE job_id=35", [], first_column::<String>)?, key);
    Ok(())
}

#[test]
fn provider_upgrade_retains_v7_queue_and_accepts_declared_keys() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = Connection::open_in_memory()?;
    seed(&mut db, catalog.reference_route(7), 7)?;
    db.execute_batch(ACTIVE)?;
    let before = queue(&db)?;
    // V7 拒绝旧白名单以外的来源。升级必须保留任务与冻结的来源，并容许通用键。
    let sql = "INSERT INTO remote_mod_jobs VALUES(35,'game',7,'dx11',?1,11,1,'附件','queued')";
    let old_error = db.execute(sql, ["fixture-mirror"]).err().and_then(|e| e.sqlite_error_code());
    assert_eq!(old_error, Some(ErrorCode::ConstraintViolation));
    apply_catalog(&mut db, catalog, (None, true))?;
    assert_eq!(queue(&db)?, before);
    for bad in ["", "a:b", "a/b", "nexus\0f", "constructor", "X", &"a".repeat(97)] {
        let error = db.execute(sql, [bad]).err().and_then(|e| e.sqlite_error_code());
        assert_eq!(error, Some(ErrorCode::ConstraintViolation), "{bad:?}");
    }
    let inserted = db.execute(sql, ["fixture-mirror"])?;
    assert_eq!(inserted, 1);
    assert_eq!(db.query_row("SELECT provider FROM remote_mod_jobs WHERE job_id=35", [], first_column::<String>)?, "fixture-mirror");
    Ok(())
}
