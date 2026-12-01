//! 以 Refinery 实际生成的历史为证据，不把手写版本号当成真实旧库。

use super::*;
use crate::checksum::hex;
use refinery_core::Runner;
use rusqlite::params;
use sha2::{Digest, Sha256};
use std::io::Write;

// 内容本身是已经使用的契约，哪怕只改 SQL 注释也会影响已有库。
const CURRENT: [(&str, &str, &str); 3] = [
    (
        "V1__launcher.sql",
        include_str!("../../../../databases/baselines/V1__launcher.sql"),
        "98e8e8837e6e0c6b9939d36e7984ecb5e21760628f433baa9cbd78d2b8770f9e",
    ),
    (
        "V2__game_directory_imports.sql",
        include_str!("../../../../databases/migrations/V2__game_directory_imports.sql"),
        "e022cd7d88cc5d05bf8298e62988b053f263073ccde0c1fa70ac8c6382364637",
    ),
    (
        "V3__game_directory_updates.sql",
        include_str!("../../../../databases/migrations/V3__game_directory_updates.sql"),
        "47a2d644dcb5aebb0d47808eaa2b66e534a94669b5d9846b8b266cde0616b583",
    ),
];

#[test]
fn launcher_sql_is_append_only_even_after_a_new_fresh_baseline() -> DatabaseResult<()> {
    let checkout = |sql: &str| hex(Sha256::digest(sql.as_bytes()));
    // 当年脚本同样不能被改成更容易通过当前分类器的变体。
    let historical = [
        "157fa9d19b59519ab07dddcb64576eb75d6f2638d76454b11d98fc866e832c0a",
        "1cf9d6af4a98767f8b7f9eca1ee876bb985852657bd2b1d2890988e7dd1c47d2",
        "54993b24a00148eed149e2c80a7860588ebd2819b975dbcfd4768ca877d48e85",
        "1ccc659d0aecc9235346139aabea5737057e61974a33f436ef4dc8a487edc3ab",
    ];
    for ((name, sql), digest) in FILES.into_iter().zip(historical) {
        assert_eq!(checkout(sql), digest, "6311800:{name}");
    }
    let released = CURRENT
        .iter()
        .map(|(name, sql, digest)| {
            assert_eq!(checkout(sql), *digest, "{name}");
            catalog::from_file(name, sql)
        })
        .collect::<DatabaseResult<Vec<_>>>()?;
    // 新增建库锚点后，已在用的 V1 路径仍须存在，不只剩最新 Runner。
    let active = catalog::active()?;
    assert!(active.routes.iter().any(|route| route.get_migrations().starts_with(&released)));
    Ok(())
}

fn seed(db: &mut Connection, migrations: &[Migration]) -> DatabaseResult<()> {
    let version = migrations.last().ok_or_else(|| DatabaseError::new("生成测试旧库", "缺少迁移前缀"))?.version();
    db.pragma_update(None, "foreign_keys", true)?;
    guarded(
        db,
        |tx| run_scripts(tx, &Runner::new(migrations)),
        // Refinery 建历史表；原宿主才会在同一事务中发布库头版本。
        |tx, _| Ok(tx.pragma_update(None, "user_version", version)?),
    )?;
    Ok(())
}

fn old(version: usize) -> DatabaseResult<Connection> {
    // 非 WAL 用例不依赖磁盘格式切换，也不触碰真实用户档案。
    let mut db = Connection::open_in_memory()?;
    seed(&mut db, &migrations(version)?)?;
    Ok(db)
}

const PRIVATE: &str = r#"{"launch":{},"account":{"api_token":"private-fixture"}}"#;
const PREFIX: &str = r#"{"path":"Launcher.exe"}"#;
// 保留执行时间也很关键：原样保留校验和但重写执行时间仍是在伪造原历史。
const ORIGINAL_HISTORY: &str = "SELECT group_concat(checksum || applied_on) FROM
    (SELECT checksum,applied_on FROM refinery_schema_history ORDER BY version)";

fn seed_values(db: &Connection, version: usize) -> DatabaseResult<String> {
    // 即使档案不会带走凭据，候选也不能用档案公开投影替代现场设置。
    let saved = db.execute("INSERT INTO game_launch_profiles VALUES('demo',?1)", [PRIVATE])?;
    assert_eq!(saved, 1);
    let directory = [0u8; 16];
    // 使用真正可反序列化的父记录。结算取消任务不需要冻结下载计划。
    let terminal = serde_json::json!({
        "id":17, "game_id":"demo", "folder":"Demo", "revision":"a".repeat(64), "phase":"cancelled", "settled":true,
        "selection":{"channel":"prod","quality":"main","version":"1"}, "directory":directory,
        "transfer_count":0, "received":0
    })
    .to_string();
    let recorded = db.execute("INSERT INTO game_tasks VALUES(17,?1,123,NULL,NULL)", [&terminal])?;
    assert_eq!(recorded, 1);
    db.execute_batch(
        "INSERT INTO proton_imports VALUES('/工具/Proton');
        UPDATE migoto_global SET enabled=1;
        UPDATE download_history_state SET revision=19;
        INSERT INTO game_resources VALUES('demo','Demo','Game',9007199254740993,'','','','[]','','','');
        INSERT INTO install_history VALUES (7,'proton','r','failed','旧结果',9,'旧错误');
        INSERT INTO install_history VALUES (8,'proton','r','complete','重试结果',10,NULL);
        INSERT INTO component_job_retries VALUES (7,8);
        DELETE FROM visible_install_history WHERE job_id=7;
        INSERT INTO install_history VALUES (17,'game','demo','cancelled','Demo',NULL,NULL);
        DELETE FROM visible_install_history WHERE job_id=17;
        UPDATE task_stages SET started_ms=101, updated_ms=102;
        INSERT INTO game_installations (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
            VALUES ('demo',21,'Demo','prod','main','1','C:/Demo/Launcher.exe',lower(hex(zeroblob(32))));
        INSERT INTO game_installation_proofs VALUES(21);",
    )?;
    seed_extension_values(db, version)?;
    Ok(terminal)
}

fn seed_extension_values(db: &Connection, version: usize) -> DatabaseResult<()> {
    // 一条前缀只拥有当年已经发布的列，不能借测试添加另一版结构。
    if version >= 2 {
        db.execute_batch("UPDATE ui_onboarding SET status='completed'")?;
    }
    if version >= 3 {
        let rebound = db.execute("UPDATE game_installations SET prefix_launcher=?1", [PREFIX])?;
        assert_eq!(rebound, 1, "启动器配置须绑定唯一的原安装");
    }
    if version >= 4 {
        // 可复用的完成包与已清除的取消项都必须保留各自的最终字节数和可见性。
        db.execute_batch(
            "INSERT INTO launcher_installer_jobs VALUES(10,'release','Setup.exe',500,'cancelled',37,'old note',1);
             INSERT INTO launcher_installer_jobs VALUES(11,'release','Setup.exe',500,'complete',500,NULL,0)",
        )?;
    }
    Ok(())
}

#[test]
fn rebuilds_each_real_prefix_with_original_values_and_inert_history() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    for version in 1..=FILES.len() {
        let source = old(version)?;
        assert!(pre_refactor(&source)?);
        // 普通迁移不能把可重建的 launcher 注册到当前升级路径。
        let rejected = refusal(catalog::active()?.inspect(&source), "旧版不能正常迁移")?;
        // 常规迁移可能先因库头较新拒绝 V4；两种诊断都必须明确禁止升级。
        let kind = std::error::Error::source(&rejected).and_then(|cause| cause.downcast_ref::<io::Error>()).map(io::Error::kind);
        assert_eq!(kind, Some(io::ErrorKind::Unsupported), "{rejected}");
        let terminal = seed_values(&source, version)?;
        let before: String = source.query_row(ORIGINAL_HISTORY, [], first_column)?;
        let path = dir.path().join(format!("candidate-{version}.sqlite3"));
        stage_pre_refactor(&source, &path)?;
        let rebuilt = Connection::open(&path)?;
        // 不依赖构建过程临时打开的连接；主文件须能以当前发布格式独立打开。
        assert_eq!(super::super::verify_snapshot(&rebuilt)?, super::super::current_version());
        assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
        assert_values(&rebuilt, version, terminal)?;
        assert_history(&rebuilt, version)?;
        // 已读过的执行时间和版本头必须仍来自原库，不是候选回写的状态。
        assert_eq!(source.query_row(ORIGINAL_HISTORY, [], first_column::<String>)?, before);
        assert_eq!(source.pragma_query_value(None, "user_version", first_column::<i32>)?, version as i32);
    }
    Ok(())
}

fn assert_values(db: &Connection, version: usize, terminal: String) -> DatabaseResult<()> {
    // 资源版本超过 JavaScript 安全整数范围，迁出不能先经通用 JSON 数字。
    let read: (String, String, String, i64, i64, i64) = db.query_row(
        "SELECT (SELECT profile FROM game_launch_profiles WHERE game_id='demo'),
            (SELECT path FROM proton_imports), (SELECT status FROM ui_onboarding),
            (SELECT enabled FROM migoto_global), (SELECT revision FROM download_history_state),
            (SELECT config_version FROM game_resources WHERE id='demo')",
        [], |row| row.try_into(),
    )?;
    let onboarding = if version >= 2 { "completed" } else { "started" };
    assert_eq!(read, (PRIVATE.into(), "/工具/Proton".into(), onboarding.into(), 1, 19, 9_007_199_254_740_993));
    // V1、V2 的安装不拥有后来增加的启动器配置；入口和独立安装证明均须保留。
    let installed: (String, Option<String>, bool) = db.query_row(
        "SELECT entry,prefix_launcher,EXISTS(SELECT 1 FROM game_installation_proofs WHERE job_id=21) FROM game_installations",
        [], |row| row.try_into(),
    )?;
    assert_eq!(installed, ("C:/Demo/Launcher.exe".into(), (version >= 3).then(|| PREFIX.to_owned()), true));
    // 结算后的父记录不再是活动任务，但仍须挡住后来重现的旧任务缓存。
    let parent: (String, String, i64) =
        db.query_row("SELECT kind,record,updated_ns FROM download_tasks WHERE job_id=17", [], |row| row.try_into())?;
    assert_eq!(parent, ("game".into(), terminal, 123));
    Ok(())
}

fn assert_history(db: &Connection, version: usize) -> DatabaseResult<()> {
    // 逐项看原可见性、时间和重试来源，不能以行数掩盖触发器又结算了一次。
    let history: (String, String, i64) = db.query_row(
        "SELECT (SELECT group_concat(job_id) FROM (SELECT job_id FROM visible_install_history ORDER BY job_id)),
            (SELECT group_concat(started_ms || '/' || updated_ms) FROM (SELECT * FROM task_stages WHERE job_id <= 8 ORDER BY sequence)),
            (SELECT failed_job FROM component_job_retries WHERE retry_job=8)",
        [], |row| row.try_into(),
    )?;
    let visible = if version >= 4 { "8,11" } else { "8" };
    assert_eq!(history, (visible.into(), "101/102,101/102".into(), 7));
    if version >= 4 {
        assert_installer(db)?;
    }
    // 恢复并未永久禁用触发器；新任务仍须在终态进入下载中心。
    db.execute_batch("INSERT INTO install_history VALUES (99,'proton','new','complete','新结果',1,NULL)")?;
    assert!(db.query_row("SELECT EXISTS(SELECT 1 FROM visible_install_history WHERE job_id=99)", [], first_column::<bool>)?);
    Ok(())
}

fn assert_installer(db: &Connection) -> DatabaseResult<()> {
    // 取消下载已传 37 字节，不可误写成 0 或整包大小。
    let installer: (String, String, String, i64, i64, String) = db.query_row(
        "SELECT h.kind,h.phase,h.display_name,h.total_bytes,s.received,h.error FROM install_history h
            JOIN task_stages s USING(job_id) WHERE h.job_id=10",
        [], |row| row.try_into(),
    )?;
    assert_eq!(installer, ("launcher_installer".into(), "cancelled".into(), "Setup.exe".into(), 500, 37, "old note".into()));
    Ok(())
}

fn refusal<T>(result: DatabaseResult<T>, context: &str) -> DatabaseResult<DatabaseError> {
    match result {
        Ok(_) => Err(DatabaseError::new("检查拒绝行为", context.to_owned())),
        Err(error) => Ok(error),
    }
}

fn require_refusal(source: &Connection, path: &Path, reason: &str) -> DatabaseResult<()> {
    // 拒绝不能留下可被误用的半成品，并须暴露可定位的拒绝原因。
    let error = refusal(stage_pre_refactor(source, path), "候选不应生成")?;
    assert!(error.to_string().contains(reason), "{error}");
    assert!(!path.exists());
    Ok(())
}

#[test]
fn known_layout_cannot_discard_unresolved_work() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("replacement.sqlite3");
    // 同号任务也须按真正的种类判定，不能接受碰巧匹配一个游戏回执的其他类型。
    for (sql, reason) in [
        ("INSERT INTO game_tasks VALUES(51,'{\"id\":51,\"phase\":\"paused\",\"settled\":false}',0,NULL,NULL)", "旧游戏任务"),
        (
            "INSERT INTO install_history VALUES(51,'game','demo','failed','Demo',NULL,NULL);
             INSERT INTO game_tasks VALUES(51,'{\"id\":51,\"game_id\":\"demo\",\"folder\":\"Demo\",\"kind\":\"migoto\",\"phase\":\"failed\",\"settled\":true}',0,NULL,NULL)",
            "类型不兼容",
        ),
        ("INSERT INTO launcher_installer_jobs(job_id,release_id,filename,size) VALUES(51,'pkg','Setup.exe',100)", "启动器安装包下载"),
        ("INSERT INTO remote_mod_jobs VALUES(51,'demo',50,'nexus',1,2,'Mod','queued')", "远程 Mod"),
        (
            // 已登记的游戏并不证明卸载结束；该意图仍可移动实际游戏目录。
            "INSERT INTO game_installations (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
                VALUES ('demo',51,'Demo','prod','main','1','Launcher.exe',lower(hex(zeroblob(32))));
             INSERT INTO game_removals VALUES(51,lower(hex(zeroblob(16))),zeroblob(32),zeroblob(32),zeroblob(32),'prepared')",
            "游戏卸载",
        ),
        ("INSERT INTO game_retirements VALUES(51,0,'stage',zeroblob(16))", "任务退役"),
        ("INSERT INTO task_stages(sequence,job_id,phase,stage,started_ms,updated_ms) VALUES(1,51,'queued','',1,1)", "任务阶段"),
        ("INSERT INTO game_maintenance_runs VALUES(51,'demo',1,'rev','{\"phase\":\"running\"}',0)", "维护任务"),
    ] {
        let source = old(4)?;
        source.execute_batch(sql)?;
        require_refusal(&source, &path, reason)?;
    }
    Ok(())
}

#[test]
fn newer_v4_in_the_current_family_is_not_historical_v4() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let mut db = Connection::open_in_memory()?;
    let mut files = CURRENT.iter().map(|(name, sql, _)| catalog::from_file(name, sql)).collect::<DatabaseResult<Vec<_>>>()?;
    // 一个合法的后续 V4 与旧 V4 编号相同，仍不是可转换的原前缀。
    files.push(catalog::from_file("V4__another_release.sql", "CREATE TABLE another_application(id INTEGER);")?);
    seed(&mut db, &files)?;
    assert!(!pre_refactor(&db)?);
    require_refusal(&db, &dir.path().join("replacement.sqlite3"), "已知重构前")?;
    Ok(())
}

#[test]
fn disallows_history_schema_or_environment_drift() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("replacement.sqlite3");
    // 原校验和的非标准数值编码也不是 Refinery 会写入的字节。
    for sql in [
        "UPDATE refinery_schema_history SET checksum='1' WHERE version=4",
        "UPDATE refinery_schema_history SET checksum='0'||checksum WHERE version=4",
        "UPDATE refinery_schema_history SET checksum='bad' WHERE version=4",
        "CREATE TABLE unauthorized(id INTEGER)",
        "PRAGMA user_version=99",
        "PRAGMA application_id=7",
    ] {
        let source = old(4)?;
        source.execute_batch(sql)?;
        assert!(!pre_refactor(&source)?, "{sql}");
        require_refusal(&source, &path, "已知重构前")?;
    }
    Ok(())
}

#[test]
fn inconsistent_old_data_and_existing_file_block_staging() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("replacement.sqlite3");
    let source = old(4)?;
    // 完整的历史记录不证明活动数据还符合外键。
    source.execute_batch("PRAGMA foreign_keys=OFF; INSERT INTO visible_install_history VALUES(99)")?;
    let integrity = refusal(pre_refactor(&source), "外键违例不能授权重建")?;
    assert!(integrity.to_string().contains("外键"), "{integrity}");
    require_refusal(&source, &path, "外键")?;
    // 即使来源完全合法也不能覆盖一个已分配的候选名称。
    // 非 SQLite 文件也须原样保留；候选路径不能先被打开以探测格式。
    let mut existing = fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    existing.write_all("保留现有文件".as_bytes())?;
    let occupied = refusal(stage_pre_refactor(&old(1)?, &path), "不得覆盖现有目标")?;
    assert!(occupied.to_string().contains("已存在"), "{occupied}");
    assert_eq!(fs::read_to_string(&path)?, "保留现有文件");
    Ok(())
}

#[test]
fn candidate_uses_the_existing_wal_snapshot_without_ending_it() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("original.sqlite3");
    let mut writer = Connection::open(&path)?;
    // 保持写者连接可用，以便在读者固定快照后实际向 WAL 提交另一代。
    seed(&mut writer, &migrations(4)?)?;
    let mode: String = writer.query_row("PRAGMA journal_mode=WAL", [], first_column)?;
    assert_eq!(mode, "wal");
    let insert = "INSERT INTO proton_imports VALUES(?1)";
    let first = writer.execute(insert, params!["/first"])?;
    assert_eq!(first, 1);
    let reader = Connection::open_with_flags(&path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = reader.unchecked_transaction()?;
    // 先借事务识别旧库，再让另一连接提交；候选不能悄悄采集新代次。
    assert!(pre_refactor(&tx)?);
    let committed = writer.execute(insert, params!["/second"])?;
    assert_eq!(committed, 1);
    let candidate = dir.path().join("candidate.sqlite3");
    stage_pre_refactor(&tx, &candidate)?;
    assert!(!tx.is_autocommit());
    let select = "SELECT group_concat(path) FROM (SELECT path FROM proton_imports ORDER BY path)";
    let rebuilt = Connection::open(candidate)?;
    assert_eq!(rebuilt.query_row(select, [], first_column::<String>)?, "/first");
    assert_eq!(writer.query_row(select, [], first_column::<String>)?, "/first,/second");
    Ok(())
}
