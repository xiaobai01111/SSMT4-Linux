//! 用真实历史 SQL、目录身份和离线 CLI 验收整库重建，不向开发桌面写测试状态。
use super::{
    Home, Result,
    business_db::{close_fixture, db, row},
    move_fixture, read_fixture, write_fixture,
};
use anyhow::Context;
use refinery_core::Migration;
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

// 任务号超过 JavaScript 安全整数，回执不能舍入现有任务身份。
const JOB: i64 = 9_007_199_254_740_993;
const GAME: &str = "fixture";
const IMPORT: &str = "game_directory_imports";
const PROFILE: &str = "game_launch_profiles";
const TOKEN: &str = "0123456789abcdef0123456789abcdef";
const MIGRATIONS: [(&str, &str); 4] = [
    ("V1__launcher.sql", include_str!("../../databases/legacy/launcher/V1__launcher.sql")),
    ("V2__onboarding.sql", include_str!("../../databases/legacy/launcher/V2__onboarding.sql")),
    ("V3__game_prefix_launcher.sql", include_str!("../../databases/legacy/launcher/V3__game_prefix_launcher.sql")),
    ("V4__launcher_installer_jobs.sql", include_str!("../../databases/legacy/launcher/V4__launcher_installer_jobs.sql")),
];

fn bind_external(h: &Home, external: &Path, live: &Connection) -> Result {
    fs::create_dir(external).context("创建测试外部根")?;
    write_fixture(external.join("Game.exe"), b"external fixture")?;
    // task ID 大于 JavaScript 的安全整数；工作区和外部目录故意分开。
    let workspace = h.root().join("Game").join(JOB.to_string());
    fs::create_dir_all(workspace.join("Prefix")).context("建立不受恢复器管理的私有前缀")?;
    write_fixture(workspace.join("Prefix/save"), b"user save")?;
    write_fixture(workspace.join(".ssmt4-import"), TOKEN)?;
    fs::set_permissions(workspace.join(".ssmt4-import"), fs::Permissions::from_mode(0o600)).context("保护原任务证明")?;
    symlink(external, workspace.join("Example")).context("建立原绑定的正文映射")?;
    // 单凭相同的绝对路径不能区别拔盘后出现的另一份游戏。
    let stat = external.metadata()?;
    let birth = stat.created()?.duration_since(UNIX_EPOCH)?;
    let identity = [stat.dev(), stat.ino(), birth.as_secs(), u64::from(birth.subsec_nanos())].map(u64::to_le_bytes).concat();
    let inserted = live.execute(
        "INSERT INTO game_directory_imports(game_id,job_id,folder,root,root_id,channel,entry,workspace_token)
        VALUES(?1,?2,'Example',?3,?4,'official','Game.exe',?5)",
        params![GAME, JOB, external.to_str().context("测试目录不是 UTF-8")?, identity, TOKEN],
    )?;
    assert_eq!(inserted, 1);
    Ok(())
}

// 外部导入在 V2 才有：先由真实桌面采集这份可信记录，再将真正的重构前 V4 置于活动路径。
fn fixture() -> Result<(Home, PathBuf)> {
    let h = Home::new()?;
    // 只启动存储服务，让首次元数据采集看到已经存在的导入而非用户绕过写者的改动。
    h.ok(&["storage-bootstrap"], None)?;
    let live = Connection::open(db(&h))?;
    // 历史表 DDL 从真实迁移器建出的库读取，而非建一张仅列名相同的表。
    let ddl: String = live.query_row("SELECT sql FROM sqlite_schema WHERE name='refinery_schema_history'", [], |r| r.get(0))?;
    let external = h.0.path().join("external");
    bind_external(&h, &external, &live)?;
    let profile = json!({"info":{"name":"trusted"}, "runtime":{
        "proton":{"version":"local:GE-Proton9-1"},
        "dxvk":{"version":"bundled"},
        "vkd3d":{"version":"local:vkd3d-2.14"},
    }});
    let seeded = live.execute(
        "INSERT INTO game_launch_profiles VALUES (?1,?2),('other','{}'),('damaged','{\"info\":{\"name\":\"damaged\"}}')",
        (GAME, profile.to_string()),
    )?;
    assert_eq!(seeded, 3);
    close_fixture(live)?;
    h.ok(&[], None)?;
    assert!(h.current_digest(IMPORT, GAME)?.is_some());
    move_fixture(db(&h), h.0.path().join("current.sqlite3"))?;
    let mut old = Connection::open(db(&h))?;
    let tx = old.transaction()?;
    tx.execute_batch(&ddl).context("创建历史迁移账本")?;
    // 名称、编号、脚本文本和 Refinery 校验和都必须来自冻结的历史版本。
    for (name, sql) in MIGRATIONS {
        let migration = Migration::unapplied(name, sql)?;
        tx.execute_batch(sql).with_context(|| format!("执行冻结的旧脚本 {name}"))?;
        let inserted = tx.execute(
            "INSERT INTO refinery_schema_history VALUES(?1,?2,'2025-01-01T00:00:00Z',?3)",
            params![migration.version(), migration.name(), migration.checksum().to_string()],
        )?;
        assert_eq!(inserted, 1);
        tx.pragma_update(None, "user_version", migration.version()).context("固定真实旧版编号")?;
    }
    // 同键两份值验证可信副本优先；独有键验证从旧库补取而非仅还原空表。
    // 私有环境值只存在于源库；业务迁出须保留它，而 IPC 预览绝不能泄露它。
    let old_profile = json!({"info":{"name":"older"},"launch":{"env":[{"key":"NEXUS_TOKEN","value":"private-fixture"}]}});
    let changed = tx.execute("INSERT INTO game_launch_profiles VALUES(?1,?2)", (GAME, old_profile.to_string()))?;
    let extra = tx.execute("INSERT INTO game_launch_profiles VALUES('legacy',?1)", [r#"{"info":{"name":"only in original"}}"#])?;
    assert_eq!((changed, extra), (1, 1));
    let committed = tx.commit();
    committed.context("提交后才让恢复器查看旧库")?;
    close_fixture(old)?;
    Ok((h, external))
}

// 确认只发送报告里的选择 ID，不发送恢复路径、业务值或来源。
fn confirm(h: &Home, report: &Value, keys: &[(&str, &str)]) -> Result<Value> {
    let items = keys.iter().map(|(kind, key)| preview(report, kind, key)["id"].as_str().expect("没有选择权限")).collect::<Vec<_>>();
    let request = json!({"reportId": report["reportId"], "items": items});
    let out = h.ok(&["ui-metadata", "rebuild"], Some(&request))?;
    Ok(serde_json::from_slice(&out.stdout)?)
}

// 按业务键而不是数组顺序判断预览，避免无关排序影响迁移验收。
fn preview<'a>(report: &'a Value, kind: &str, key: &str) -> &'a Value {
    report["rebuild"]["items"]
        .as_array()
        .expect("缺少重建清单")
        .iter()
        .find(|i| i["kind"] == kind && i["key"] == key)
        .unwrap_or_else(|| panic!("缺少预览 {kind}/{key}：{report}"))
}

#[test]
fn pre_refactor_rebuild_recovers_profiles_and_external_task_without_claiming_the_game() -> Result {
    let (h, external) = fixture()?;
    let path = db(&h);
    let original = fs::read(&path)?;
    let ino = path.metadata()?.ino();
    let report = h.check()?;
    assert_eq!(report["rebuild"]["blocker"], Value::Null, "{report}");
    assert_eq!(preview(&report, IMPORT, GAME)["status"], "trusted");
    assert_eq!(preview(&report, PROFILE, "legacy")["status"], "original");
    assert!(preview(&report, "database", "schema")["id"].is_null());
    let launch = preview(&report, PROFILE, GAME);
    assert_eq!(launch["game"], GAME);
    assert_eq!(launch["runtimeRefs"], json!(["Proton: GE-Proton9-1", "VKD3D: vkd3d-2.14"]));
    assert_eq!(row(&report, "database", "schema")["actions"], json!([]));
    assert!(!report.to_string().contains("private-fixture"));
    let queued = confirm(&h, &report, &[(IMPORT, GAME), (PROFILE, GAME)])?;
    assert_eq!((queued["pending"].as_bool(), queued["rebuiltAt"].as_u64()), (Some(true), None));
    assert!(queued["databaseRebuildReceipt"].is_null());
    assert_eq!(queued["planProgress"], json!({"scope":"database","phase":"queued","items":[]}));
    assert_eq!(read_fixture(&path)?, original);
    // 只让临时恢复索引拒绝清理已发布的阶段；真实业务库换名成功也不能提前签发回执。
    let index = Connection::open(h.metadata().join("index.sqlite3"))?;
    let reject_settlement = "CREATE TRIGGER refuse_rebuild_finish BEFORE DELETE ON state
        WHEN OLD.name='databaseStage' BEGIN SELECT RAISE(ABORT,'test settlement'); END";
    index.execute_batch(reject_settlement)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_ne!(path.metadata()?.ino(), ino);
    let pending = h.json(&["ui-metadata", "status"])?;
    assert_eq!(pending["pending"], true);
    assert!(pending["rebuiltAt"].is_null() && pending["databaseRebuildReceipt"].is_null());
    index.execute_batch("DROP TRIGGER refuse_rebuild_finish")?;
    // 排队不是执行：直到这一步都不启动下载或触发数据表结算。
    // 签发回执后，新库和保全目录里的旧库必须是不同的 inode。
    let finished = h.json(&["ui-metadata", "apply"])?;
    assert!(finished["rebuiltAt"].as_u64().is_some() && finished["pending"] == false, "{finished}");
    assert!(finished["planProgress"].is_null(), "重建成功不能冒充逐项恢复回执");
    assert_rebuild_receipt(&report, &finished)?;
    assert_eq!(h.json(&["ui-metadata", "status"])?["databaseRebuildReceipt"], finished["databaseRebuildReceipt"]);
    let new = Connection::open(&path)?;
    let binding: (i64, String, String, String) =
        new.query_row("SELECT job_id,root,entry,workspace_token FROM game_directory_imports WHERE game_id=?1", [GAME], |r| r.try_into())?;
    let expected: (i64, String, String, String) = (JOB, external.to_str().context("丢失外部路径")?.into(), "Game.exe".into(), TOKEN.into());
    assert_eq!(expected, binding);
    for (key, value) in [(GAME, "trusted"), ("legacy", "only in original")] {
        assert_eq!(
            new.query_row("SELECT json_extract(profile,'$.info.name') FROM game_launch_profiles WHERE game_id=?1", [key], |r| r
                .get::<_, String>(0))?,
            value
        );
    }
    let query = "SELECT json_extract(profile,'$.launch.env[0].value') FROM game_launch_profiles WHERE game_id=?1";
    let secret: String = new.query_row(query, [GAME], |r| r.get(0))?;
    assert_eq!(secret, "private-fixture");
    // 恢复导入关系不会授予受管卸载权，也不重置私有前缀。
    assert_eq!(new.query_row("SELECT count(*) FROM game_installations", [], |r| r.get::<_, i64>(0))?, 0);
    assert_eq!(read_fixture(external.join("Game.exe"))?, b"external fixture");
    assert_eq!(read_fixture(h.root().join(format!("Game/{JOB}/Prefix/save")))?, b"user save");
    // 比较原 inode 和全部字节，不能让后来复制的一份空库充当“原件已保全”。
    let backup = fs::read_dir(path.parent().context("活动库缺少父目录")?)?
        .collect::<std::io::Result<Vec<_>>>()?
        .into_iter()
        .map(|e| e.path().join("original/ssmt4.sqlite3"))
        .find(|p| p.is_file())
        .expect("缺少旧原件");
    assert_eq!((backup.metadata()?.ino(), read_fixture(backup)?), (ino, original));
    // 从新会话使用旧格式时只允许展示时间。
    index.execute_batch("DELETE FROM state WHERE name='databaseRebuildReceipt'; INSERT INTO state VALUES('rebuiltAt','1234')")?;
    let legacy = h.json(&["ui-metadata", "status"])?;
    assert_eq!(legacy["rebuiltAt"], 1234);
    assert!(legacy["databaseRebuildReceipt"].is_null());
    Ok(())
}

fn assert_rebuild_receipt(report: &Value, finished: &Value) -> Result {
    let detail = finished["databaseRebuildReceipt"].as_array().context("数据库回执缺少明细")?;
    let entries = report["rebuild"]["items"].as_array().unwrap();
    // 明细以预览顺序编号；未确认项和未核验项的回执含义不同。
    for (kind, key, category, outcome) in [
        (IMPORT, GAME, IMPORT, "verified"),
        (PROFILE, GAME, PROFILE, "verifiedPublicOnly"),
        (PROFILE, "legacy", PROFILE, "notSelected"),
        ("database", "*", "database-other", "notVerified"),
        ("database", "schema", "database-schema", "verified"),
    ] {
        let number = entries.iter().position(|entry| entry["kind"] == kind && entry["key"] == key).unwrap() + 1;
        assert_eq!(detail[number - 1], json!({"number":number, "kind":category, "outcome":outcome}));
    }
    Ok(())
}

#[test]
fn changed_external_identity_or_new_pending_work_never_switches_the_original() -> Result {
    let (h, external) = fixture()?;
    let first = h.check()?;
    confirm(&h, &first, &[(IMPORT, GAME), (PROFILE, GAME)])?;
    // 在确认与执行之间以同名目录替换；不能依靠仍存在的同名 EXE 通过核验。
    move_fixture(&external, external.with_extension("saved"))?;
    fs::create_dir(&external).context("模拟同挂载点上的另一目录")?;
    write_fixture(external.join("Game.exe"), b"different owner")?;
    let path = db(&h);
    let original = fs::read(&path)?;
    h.reject(&["ui-metadata", "apply"])?;
    assert_eq!(read_fixture(&path)?, original);
    let fresh = h.check()?;
    assert!(fresh["rebuild"]["blocker"].is_null());
    let import = preview(&fresh, IMPORT, GAME);
    assert_eq!(import["status"], "unavailable");
    assert!(import["id"].is_null() && import["reason"].is_string());
    h.ok(&["ui-metadata", "cancel"], None)?;
    // 恢复原目录后再引入未完成下载，从而区分是任务拦截，而不是旧的目录故障。
    move_fixture(&external, external.with_extension("replacement"))?;
    move_fixture(external.with_extension("saved"), &external)?;
    let old = Connection::open(&path)?;
    let sql = "INSERT INTO launcher_installer_jobs(job_id,release_id,filename,size) VALUES(42,'official','setup.exe',128)";
    let inserted = old.execute(sql, [])?;
    assert_eq!(inserted, 1);
    close_fixture(old)?;
    let before = fs::read(&path)?;
    let blocked = h.check()?;
    // 无论绕过 UI 直接确认，还是先改变预览，宿主都不得移动暂停任务的来源。
    assert!(blocked["rebuild"]["blocker"].is_string(), "{blocked}");
    let attempt = h.run(&["ui-metadata", "rebuild"], Some(&json!({"reportId":blocked["reportId"],"items":[]})))?;
    assert!(!attempt.status.success());
    assert_eq!(read_fixture(&path)?, before);
    Ok(())
}

#[test]
fn damaged_trusted_content_after_rebuild_confirmation_preserves_old_database() -> Result {
    let (h, _) = fixture()?;
    confirm(&h, &h.check()?, &[(PROFILE, GAME)])?;
    let path = db(&h);
    let before = fs::read(&path)?;
    let digest = h.current_digest(PROFILE, GAME)?.context("已确认的启动配置没有恢复点")?;
    // 破坏已经被计划固定的对象，防止只在预览时验证摘要而发布时不再核对。
    write_fixture(h.metadata().join("objects").join(digest), b"damaged contents")?;
    h.reject(&["ui-metadata", "apply"])?;
    assert!(h.json(&["ui-metadata", "status"])?["databaseRebuildReceipt"].is_null());
    assert_eq!(read_fixture(&path)?, before);
    let old = Connection::open(path)?;
    assert_eq!(
        old.query_row("SELECT json_extract(profile,'$.info.name') FROM game_launch_profiles WHERE game_id='fixture'", [], |r| r
            .get::<_, String>(0))?,
        "older"
    );
    Ok(())
}

#[test]
fn missing_database_restores_only_selected_rows_and_keeps_offline_head() -> Result {
    let (h, external) = fixture()?;
    let path = db(&h);
    // 首份库和外部磁盘各自移开，恢复不能把二者的缺失混成同一项删除。
    move_fixture(&path, h.0.path().join("parked.sqlite3"))?;
    let offline = external.with_extension("offline");
    move_fixture(&external, &offline)?;
    let import_head = h.current_digest(IMPORT, GAME)?.context("缺少原导入恢复点")?;
    let healthy_head = h.current_digest(PROFILE, "other")?.context("缺少未选可信头")?;
    let damaged = h.current_digest(PROFILE, "damaged")?.context("缺少待破坏的恢复点")?;
    // 使用另一明确可信的项作为损坏原件，不能把离线现场和信任对象损坏混为一谈。
    write_fixture(h.metadata().join("objects").join(damaged), b"damaged object")?;
    let report = h.check()?;
    // 未核验项留在报告里，不取代可用配置的选择权限。
    assert!(report["rebuild"]["blocker"].is_null(), "{report}");
    let unavailable = preview(&report, IMPORT, GAME);
    assert_eq!(unavailable["reason"], "dataRecovery.reason.importOffline");
    assert!(unavailable["id"].is_null());
    let broken = preview(&report, PROFILE, "damaged");
    assert!(broken["reason"].is_string() && broken["id"].is_null());
    // 普通报告也有稳定 ID，但不可选记录不能借那个 ID 绕过专用预览。
    let id = preview(&report, PROFILE, GAME)["id"].as_str().context("可恢复配置没有选择 ID")?;
    for items in [json!([]), json!([id, id]), json!([id, row(&report, IMPORT, GAME)["id"]])] {
        let input = json!({"reportId":report["reportId"],"items":items});
        let rejected = h.run(&["ui-metadata", "rebuild"], Some(&input))?;
        assert!(!rejected.status.success() && !path.exists(), "非法选择 {input} 不应排队或创建主库");
    }
    confirm(&h, &report, &[(PROFILE, GAME)])?;
    let applied = h.json(&["ui-metadata", "apply"])?;
    assert_eq!(applied["pending"], false, "{applied}");
    // 核对真实登记数；能发布结构不能证明没有误恢复另一个健康配置。
    let active = Connection::open(path)?;
    let live: (String, i64, i64) = active.query_row(
        "SELECT (SELECT game_id FROM game_launch_profiles), (SELECT count(*) FROM game_launch_profiles), (SELECT count(*) FROM game_directory_imports)",
        [], |r| r.try_into(),
    )?;
    assert_eq!(live, (GAME.into(), 1, 0));
    assert_eq!(h.current_digest(IMPORT, GAME)?.as_deref(), Some(import_head.as_str()));
    assert_eq!(h.current_digest(PROFILE, "other")?.as_deref(), Some(healthy_head.as_str()));
    // 同一个 inode 在原路径重现后仍可用原可信记录恢复。
    move_fixture(&offline, &external)?;
    let report = h.check()?;
    let import = row(&report, IMPORT, GAME);
    assert!(import["actions"].as_array().is_some_and(|actions| actions.contains(&json!("restore"))), "{import}");
    Ok(())
}
