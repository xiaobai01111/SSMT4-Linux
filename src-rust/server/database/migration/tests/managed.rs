//! 历史和外部导入不是文件归属证明，只有当前安装登记可以用于定位受管树。
//!
//! 这些测试直接写入发布结构，检查权限约束来自数据库而非调用者惯例。
//! 回执、阶段记录和临时检查点在同一业务插入时发生变化，但其保留规则不同。

use super::*;

/// SQLite 的 ANY 列应保留整数和文本各自的实际存储类型。
#[test]
fn registered_versions_keep_large_integers_and_accept_patch_versions() -> DatabaseResult<()> {
    let mut db = Connection::open_in_memory()?;
    apply_memory(&mut db)?;
    db.execute_batch(
        "INSERT INTO game_resources VALUES
        ('demo','Demo','示例',9007199254740993,'index','icon','','[]','','','摘要')",
    )?;
    // 不能经浮点转换，也不能丢掉同一登记的修订摘要。
    let sql = "SELECT config_version FROM game_resources WHERE id='demo' AND revision='摘要'";
    assert_eq!(db.query_row(sql, [], |r| r.get::<_, i64>(0))?, 9007199254740993);
    db.execute_batch("UPDATE game_resources SET config_version='1.0.1' WHERE id='demo'")?;
    assert_eq!(db.query_row(sql, [], |r| r.get::<_, String>(0))?, "1.0.1");
    Ok(())
}

#[test]
fn history_and_imports_do_not_grant_uninstall_rights() -> DatabaseResult<()> {
    let mut db = Connection::open_in_memory()?;
    apply_memory(&mut db)?;
    db.execute_batch(
        "INSERT INTO install_history(job_id,kind,release_id,phase,display_name)
         VALUES (1,'dxvk','old','complete','Old');
         INSERT INTO proton_imports(path) VALUES ('/external/tool')",
    )?;
    // 用户保留的任务或外部路径都不能因同名而取得受管文件的卸载权限。
    let snapshot = db.query_row(
        "SELECT (SELECT phase FROM install_history WHERE release_id='old'),
                (SELECT path FROM proton_imports), (SELECT count(*) FROM managed_installations)",
        [],
        |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, u32>(2)?)),
    )?;
    assert_eq!(snapshot, ("complete".into(), "/external/tool".into(), 0));
    // STRICT 必须来自实际 SQLite 表定义，
    // 而不是建表 SQL 中偶然出现的字符串。
    let strict: bool =
        db.query_row("SELECT strict FROM pragma_table_list WHERE name='managed_installations'", [], |r| r.get::<_, bool>(0))?;
    assert!(strict);
    verify_registry_keys(&db)
}

// 发布标识按 kind 分区，落盘路径则由同一 kind 下的目录对确定。
fn verify_registry_keys(db: &Connection) -> DatabaseResult<()> {
    let mut add = db.prepare(
        "INSERT INTO managed_installations(kind,release_id,family_name,version,family_dir,
         version_dir,package_type) VALUES (?1,?2,'Runtime','v1','Runtime',?3,'unknown')",
    )?;
    for kind in ["dxvk", "vkd3d", "sample-component"] {
        // 相同附件标识只在同类内唯一，目标所有权同样不能跨类占用。
        let inserted = add.execute([kind, "one", "v1"])?;
        assert_eq!(inserted, 1);
    }
    // 每次分别只破坏一项约束，不能把连接错误或格式错误当成数据库保护。
    use rusqlite::ffi::{SQLITE_CONSTRAINT_CHECK, SQLITE_CONSTRAINT_PRIMARYKEY, SQLITE_CONSTRAINT_UNIQUE};
    for (fields, expected) in [
        (["dxvk", "two", "v1"], SQLITE_CONSTRAINT_UNIQUE),
        (["dxvk", "one", "v2"], SQLITE_CONSTRAINT_PRIMARYKEY),
        (["../outside", "two", "v1"], SQLITE_CONSTRAINT_CHECK),
    ] {
        let attempt = add.execute(fields);
        match attempt {
            Err(rusqlite::Error::SqliteFailure(error, _)) if error.extended_code == expected => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                return Err(DatabaseError::new("安装登记未受到约束", format!("{fields:?}")));
            }
        }
    }
    Ok(())
}

/// 首次终态清除临时检查点；重放不新增阶段，也不反转用户清空可见记录的选择。
#[test]
fn fresh_history_settles_once_and_replay_does_not_restore_visibility() -> DatabaseResult<()> {
    let mut db = Connection::open_in_memory()?;
    apply_memory(&mut db)?;
    let insert = "INSERT INTO install_history(job_id,kind,release_id,phase,display_name)
        VALUES (?1,?2,'旧任务',?3,'旧记录') ON CONFLICT(job_id) DO NOTHING";
    let staged = db.execute("INSERT INTO sophon_candidates VALUES (3,'plan',zeroblob(16))", [])?;
    assert_eq!(staged, 1);
    for (id, kind, phase) in [(3, "game", "complete"), (8, "proton", "failed"), (4, "game", "cancelled")] {
        let inserted = db.execute(insert, (id, kind, phase))?;
        assert_eq!(inserted, 1, "未能写入回执：{kind} {phase}");
    }
    let listed = "SELECT group_concat(job_id,',') FROM (SELECT job_id FROM visible_install_history ORDER BY job_id)";
    assert_eq!(db.query_row(listed, [], |r| r.get::<_, String>(0))?, "3,4,8");
    let remaining = "SELECT count(*) FROM sophon_candidates";
    let candidates: i64 = db.query_row(remaining, [], |r| r.get(0))?;
    assert_eq!(candidates, 0);
    // 一次业务结算只增加一条阶段记录，重启和重复终态不能重新显示已清除的记录。
    db.execute_batch("DELETE FROM visible_install_history; UPDATE download_history_state SET revision=1")?;
    apply_memory(&mut db)?;
    let replayed = db.execute(insert, (3, "game", "complete"))?;
    assert_eq!(replayed, 0, "重复结算不应插入旧号");
    assert_eq!(db.query_row(listed, [], |r| r.get::<_, Option<String>>(0))?, None);
    let counts: (i64, i64, i64) = db.query_row(
        "SELECT count(*),(SELECT revision FROM download_history_state),
                (SELECT count(*) FROM task_stages) FROM install_history",
        [],
        |r| r.try_into(),
    )?;
    assert_eq!(counts, (3, 1, 3));
    Ok(())
}

#[test]
fn shared_launcher_history_preserves_partial_progress() -> DatabaseResult<()> {
    let mut db = Connection::open_in_memory()?;
    apply_memory(&mut db)?;
    // 公共终态从已有阶段继续结算，失败字节不能被整包长度覆盖。
    db.execute_batch(
        "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total) VALUES (7,'downloading','',1,2,31,123);
         INSERT INTO install_history VALUES (7,'launcher_installer','demo','failed','新版.exe',123,'断流');",
    )?;
    let state: (i64, i64, String, i64) = db.query_row(
        "SELECT received,total,error,v.job_id FROM task_stages s JOIN visible_install_history v ON v.job_id=s.job_id
         WHERE s.phase='failed'",
        [],
        |r| r.try_into(),
    )?;
    assert_eq!(state, (31, 123, "断流".into(), 7));
    Ok(())
}

#[test]
fn declared_resource_upgrade_preserves_install_history_and_queue() -> DatabaseResult<()> {
    let catalog = catalog::active()?;
    let mut db = Connection::open_in_memory()?;
    super::compatibility::seed(&mut db, catalog.reference_route(7), 7)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.execute_batch(
        "INSERT INTO managed_installations(kind,release_id,family_name,version,family_dir,version_dir,package_type)
         VALUES('dxvk','retained','Runtime','v1','Runtime','v1','binary');
         INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes)
         VALUES (81,'dxvk','retained','failed','Old',91),(82,'dxvk','retained','complete','New',92);
         DELETE FROM visible_install_history WHERE job_id=81;
         INSERT INTO component_job_retries VALUES(81,82);
         INSERT INTO remote_mod_jobs VALUES
           (83,'game',7,'dx11','nexus',11,1,'附件','publishing');
         INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total)
           VALUES(83,'publishing','',100,100,12,24);",
    )?;
    let snapshot = |db: &Connection| -> DatabaseResult<(i64, i64, String, i64, i64)> {
        Ok(db.query_row(
            "SELECT (SELECT count(*) FROM managed_installations),
             (SELECT received FROM task_stages WHERE job_id=83),
             (SELECT group_concat(job_id) FROM visible_install_history),
             (SELECT retry_job FROM component_job_retries WHERE failed_job=81),
             (SELECT count(*) FROM remote_mod_jobs WHERE provider='nexus' AND phase='publishing')",
            [],
            |row| row.try_into(),
        )?)
    };
    let before = snapshot(&db)?;
    apply_catalog(&mut db, catalog, (None, true))?;
    assert_eq!(snapshot(&db)?, before);
    assert!(db.query_row("SELECT strict FROM pragma_table_list WHERE name='managed_installations'", [], |row| row.get::<_, bool>(0))?);
    // 新库只按标识形状约束。资源是否存在仍由业务入口核对。
    db.execute_batch(
        "INSERT INTO managed_installations(kind,release_id,family_name,version,family_dir,version_dir,package_type)
        VALUES('fixture-library','release','Runtime','v1','Runtime','v1','binary')",
    )?;
    assert_eq!(db.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |row| row.get::<_, i64>(0))?, 0);
    Ok(())
}
