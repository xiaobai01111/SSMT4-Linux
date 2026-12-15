//! 在临时安装中直接写入历史回执，验证桌面读取和重启动作的真实原生授权。
use super::{Home, Result, Value, home_games, json, write_fixture};
use rusqlite::{Connection, OpenFlags};

#[test]
fn cached_choices_reject_invalid_previous_and_translate_legacy_browser_reasons() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    // 使用现有索引的读写句柄注入损坏值；不允许误建一个空库蒙混过关。
    let db = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let latest = h.check()?;
    // 只污染检查缓存。核对范围、索引权限和可信对象仍来自真实临时安装。
    let first_item = |report: Value| -> Result<Value> {
        let updated = db.execute("UPDATE state SET value=?1 WHERE name='report'", [report.to_string()])?;
        assert_eq!(updated, 1);
        let result = h.json(&["ui-metadata", "status"])?;
        let text: String = db.query_row("SELECT value FROM state WHERE name='report'", [], |r| r.get(0))?;
        assert_eq!(serde_json::from_str::<Value>(&text)?, report, "查看不应重写缓存");
        Ok(result["items"][0].clone())
    };
    // 顶层也是来自磁盘的 JSON，非对象仍须返回受限报告，不能触发索引写入。
    assert_eq!(first_item(json!([]))?["id"], "repository");
    let read_choice = |row: &Value| first_item(json!({"reportId": latest["reportId"], "mode": "recovery", "items": [row]}));
    let previous = json!({
        "id": "a".repeat(64), "kind":"game_launch_profiles","key":"demo","state":"changed",
        "fields":["profile.info"],"actions":["restore"],"generation":2,"source":"previous"
    });
    assert_eq!(read_choice(&previous)?, previous);
    // 不接受当前代、无关业务、非还原动作、非字段列表或伪造的组凭据。
    for (field, value) in [
        ("generation", json!(1)),
        ("kind", json!("migoto_importer_options")),
        ("actions", json!(["restore", "accept"])),
        ("fields", json!("profile.info")),
        ("receiptGroup", json!("a".repeat(64))),
        ("repairableGameEvidence", json!(true)),
    ] {
        let mut row = previous.clone();
        row[field] = value;
        let rejected = read_choice(&row)?;
        assert_eq!(rejected["id"], "repository");
        assert_eq!(rejected["actions"], json!([]));
    }
    // 旧版中文诊断只对浏览器报告投影为翻译键，其他业务的相同文字不能被改写。
    let mut offline = json!({"kind":"browser-bookmarks","reason":"Chromium 档案须离线核对"});
    assert_eq!(read_choice(&offline)?["reason"], "dataRecovery.reason.browserOfflineRequired");
    offline["kind"] = json!("metadata");
    assert_eq!(read_choice(&offline)?, offline);
    Ok(())
}

#[test]
fn cached_rebuild_previews_keep_only_their_own_selectable_rows() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let db = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let latest = h.check()?;
    let inspect_preview = |name: &str, preview: &Value| -> Result<Value> {
        let mut report = json!({"reportId":latest["reportId"], "mode":"recovery","items":[]});
        report[name] = preview.clone();
        let updated = db.execute("UPDATE state SET value=?1 WHERE name='report'", [report.to_string()])?;
        assert_eq!(updated, 1);
        h.json(&["ui-metadata", "status"])
    };
    // 先确认有效的依赖会原样送达，再分别破坏可选性、依赖和清单结构。
    let database = json!({"schemaOnly":false,"blocker":null,"items":[{
        "kind":"game_launch_profiles","key":"demo","id":"a".repeat(64),"status":"trusted",
        "needsConfiguration":[],"requires":"b".repeat(64)
    }]});
    assert_eq!(inspect_preview("rebuild", &database)?["rebuild"], database);
    for (field, value) in
        [("status", json!("archive")), ("requires", json!("damaged")), ("kind", json!("database")), ("needsConfiguration", Value::Null)]
    {
        let mut damaged = database.clone();
        damaged["items"][0][field] = value;
        assert_eq!(inspect_preview("rebuild", &damaged)?["items"][0]["id"], "repository");
    }
    // 浏览器的占位条目仅供说明，不可带选择凭据；阻断状态必须显式出现。
    let mut browser = json!({"blocker":null,"items":[{"kind":"browser","origin":null,"reason":"unavailable"}]});
    let name = "browserProfileRebuild";
    assert_eq!(inspect_preview(name, &browser)?[name], browser);
    browser["items"][0]["id"] = json!("c".repeat(64));
    assert_eq!(inspect_preview(name, &browser)?["items"][0]["id"], "repository");
    assert_eq!(inspect_preview(name, &json!({"items":[]}))?["items"][0]["id"], "repository");
    Ok(())
}

#[test]
fn invalid_rebuild_receipt_never_authorizes_restart_or_reports_success() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    let db = Connection::open_with_flags(h.metadata().join("index.sqlite3"), OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let receipt = json!({"at":1, "items":[{"number":1, "kind":"database-schema", "outcome":"verified"}]});
    // 只有完整的同域回执可以交付给窗口，且已完成的重建不再申请重启。
    let status = |value: &Value| -> Result<Value> {
        let sql = "INSERT OR REPLACE INTO state(name,value) VALUES ('databaseRebuildReceipt',?1)";
        let updated = db.execute(sql, [value.to_string()])?;
        assert_eq!(updated, 1);
        let response = h.json(&["ui-metadata", "restart"])?;
        assert_eq!(response["restart"], false);
        Ok(response["value"].clone())
    };
    assert_eq!(status(&receipt)?["databaseRebuildReceipt"], receipt["items"]);
    // 保持反序列化类型正确，单独破坏时钟范围、顺序和领域归属。
    let mut wrong_time = receipt.clone();
    wrong_time["at"] = json!(8_640_000_000_000_001_u64);
    let mut other_domain = receipt.clone();
    other_domain["items"][0]["kind"] = json!("browser-bookmarks");
    let mut unordered = receipt.clone();
    unordered["items"][0]["number"] = json!(2);
    for invalid in [wrong_time, other_domain, unordered, json!({"at":1,"items":[]})] {
        let report = status(&invalid)?;
        assert_eq!(report["items"][0]["id"], "repository");
        assert!(report["databaseRebuildReceipt"].is_null());
    }
    Ok(())
}

#[test]
fn restart_permission_uses_the_live_plan_in_its_own_domain() -> Result {
    let h = Home::new()?;
    h.ok(&[], None)?;
    // 固定一份可核验的选择，再从外部修改它，产生真实的恢复待办。
    h.json(&["ui-preferences", "home-games", "select", "first"])?;
    let before = std::fs::read_to_string(h.conf())?;
    let edited = super::replace_first_game(&before, "second");
    assert_ne!(before, edited);
    write_fixture(h.conf(), &edited)?;
    let report = h.check()?;
    h.choose_item(&report, home_games(&report), "restore")?;
    // 复用真实选择，在没有离线应用的前提下切换重启授权。
    let metadata = ["ui-metadata", "restart"];
    let storage = ["ui-storage", "restart"];
    assert_eq!(h.json(&metadata)?["restart"], true);
    assert_eq!(h.json(&storage)?["restart"], false);
    h.json(&["ui-metadata", "cancel"])?;
    assert_eq!(h.json(&metadata)?["restart"], false);
    assert_eq!(std::fs::read_to_string(h.conf())?, edited);
    // 迁移请求同样只核对计划，不提前切换目录。
    let target = h.0.path().join("next");
    std::fs::create_dir(&target)?;
    let scheduled = h.json(&["ui-storage", "set", "config", target.to_str().unwrap()])?;
    let permission = h.json(&storage)?;
    assert_eq!(permission["restart"], true);
    assert_eq!(permission["value"], scheduled);
    h.json(&["ui-storage", "cancel"])?;
    assert_eq!(h.json(&storage)?["restart"], false);
    // 重启控制请求不接受目标路径、模式或资源开关。
    h.reject(&["ui-storage", "restart", "data"])?;
    h.reject(&["ui-metadata", "restart", "--browser-unavailable"])?;
    Ok(())
}
