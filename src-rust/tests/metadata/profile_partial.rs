//! 只发布明确选择且可验证的记录；缺损和凭据提示不能影响同源兄弟项。
use super::{
    ACTION, APPLY, Home, KIND, Result, STATIC, STATUS, assert_published, configure_worker, key, missing_with, no_profile, options,
    read_fixture, records, write_fixture,
};
use anyhow::Context;
use serde_json::{Value, json};

fn assert_preview(report: &Value) -> Result<&Value> {
    // 可选与不可选项仍须同屏说明；报告不得公开凭据草稿里的启动参数。
    let available = options(report).iter().filter(|item| item["id"].is_string()).collect::<Vec<_>>();
    let unavailable = options(report).iter().filter(|item| item["id"].is_null()).collect::<Vec<_>>();
    assert!(report["browserProfileRebuild"]["blocker"].is_null(), "{report}");
    assert!(available.iter().any(|item| item["kind"] == KIND));
    assert!(available.iter().any(|item| item["kind"] == "browser-draft"));
    assert!(unavailable.iter().any(|item| item["reason"].as_str().is_some_and(|s| s.contains("完整性"))));
    assert!(unavailable.iter().any(|item| item["reason"].as_str().is_some_and(|s| s.contains("凭据"))));
    assert!(!report.to_string().contains("--quiet"));
    Ok(available.into_iter().find(|item| item["kind"] == "browser-draft").context("健康草稿不可选")?)
}

fn reject_invalid_selections(home: &Home, report: &Value, draft: &Value) -> Result {
    // 空、未知和重复 ID 都不能代表用户选择了一个可验证的草稿。
    for invalid in [
        json!({"reportId":report["reportId"]}),
        json!({"reportId":report["reportId"],"items":[]}),
        json!({"reportId":report["reportId"],"items":["unknown"]}),
        json!({"reportId":report["reportId"],"items":[draft["id"],draft["id"]]}),
    ] {
        assert!(!home.run(ACTION, Some(&invalid))?.status.success());
    }
    Ok(())
}

fn active_records(home: &Home) -> Result<Value> {
    // 直接读出已发布的档案，不拿待办里的目标或回执替代实际读回。
    let bytes = read_fixture(home.root().join("electron/IndexedDB/record.json"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

fn expected_outcome(item: &Value, draft: &Value) -> &'static str {
    if item["id"] == draft["id"] {
        return "verified";
    }
    if item["id"].is_string() {
        return "notSelected";
    }
    if item["reason"].as_str().is_some_and(|reason| reason.contains("凭据")) {
        return "needsConfiguration";
    }
    "unavailable"
}

fn assert_rebuild_receipt(checked: &Value, preview: &Value, draft: &Value) -> Result {
    // 确认时的项目顺序和完整覆盖范围都属于回执，包含未选与不可选项。
    let detail = checked["browserProfileRebuildReceipt"].as_array().context("浏览器档案回执缺少明细")?;
    for (index, item) in options(preview).iter().enumerate() {
        let outcome = expected_outcome(item, draft);
        assert_eq!(detail[index], json!({"number":index+1, "kind":item["kind"], "outcome":outcome}));
    }
    assert_eq!(detail.len(), options(preview).len());
    Ok(())
}

fn restore_bookmarks(home: &Home, checked: &Value, both: Value) -> Result {
    // 未选择的书签不算完成，也不妨碍随后通过常规逐项入口核验。
    let bookmark = super::super::bookmark(checked, STATIC);
    assert_eq!(bookmark["state"], "missing");
    assert_eq!(bookmark["actions"], json!(["restore"]));
    let follow_up = json!({"reportId":checked["reportId"],"items":[{"id":bookmark["id"],"action":"restore"}]});
    home.ok(&["ui-metadata", "plan"], Some(&follow_up))?;
    // 后续逐项还原只更换维护进程要写入的值，同一可执行夹具仍保持不变。
    write_fixture(home.0.path().join("approved.json"), both.to_string())?;
    let restored = home.json(APPLY)?;
    assert_eq!(super::super::bookmark(&restored, STATIC)["state"], "consistent");
    assert_eq!(restored["browserProfileRebuildReceipt"], checked["browserProfileRebuildReceipt"]);
    assert_eq!(active_records(home)?, both);
    Ok(())
}

#[test]
fn complete_bookmarks_and_game_draft_survive_a_damaged_head_and_a_credential_draft() -> Result {
    let mut source = records("私有书签");
    source["records"]["draft:game:good"] = json!({"formatVersion":1,"draft":{"launch":{"migotoEnabled":false}}});
    source["records"]["draft:game:damaged"] = json!({"formatVersion":1,"draft":{"launch":{"args":"--bad"}}});
    source["records"]["draft:preview"] = json!({
        "formatVersion":1,"draft":{"launch":{"args":"--quiet"}},"needsConfiguration":["environment"]
    });
    let home = missing_with(&source)?;
    // 只破坏一个草稿，其他同源记录和凭据提示仍须单独显示。
    let digest = home.current_digest("browser-draft", &format!("{}:game:damaged", key(STATIC)))?.context("缺少草稿可信头")?;
    write_fixture(home.metadata().join("objects").join(digest), b"damaged")?;
    let report = home.check()?;
    let draft = assert_preview(&report)?;
    // 确认仅携带健康草稿的不透明 ID，不能借页面提交带凭据的正文。
    let selected = json!({"reportId":report["reportId"],"items":[draft["id"]]});
    reject_invalid_selections(&home, &report, draft)?;
    let approved = json!({"records":{"draft:game:good":source["records"]["draft:game:good"]},"unreadable":[],"credentials":[]});
    configure_worker(&home, &approved)?;
    home.ok(ACTION, Some(&selected))?;
    no_profile(&home);
    let index = rusqlite::Connection::open(home.metadata().join("index.sqlite3"))?;
    // 仅中断结算；文件已经发布也不能提前签发完整回执。
    index.execute_batch(
        "CREATE TRIGGER refuse_profile_finish BEFORE DELETE ON state
        WHEN OLD.name='browserProfilePlan' BEGIN SELECT RAISE(ABORT,'test settlement'); END",
    )?;
    home.reject(APPLY)?;
    assert_eq!(active_records(&home)?, approved);
    let pending = home.json(STATUS)?;
    assert_eq!(pending["pending"], true);
    assert!(pending["browserProfileRebuiltAt"].is_null() && pending["browserProfileRebuildReceipt"].is_null());
    // 用同一待办继续结算，不重新确认或把未选的记录变成已验证。
    // 健康书签保留在可信库，后续逐项恢复仍可引用它。
    index.execute_batch("DROP TRIGGER refuse_profile_finish")?;
    assert_published(&home)?;
    assert_eq!(active_records(&home)?, approved);
    assert!(home.current_digest(KIND, &key(STATIC))?.is_some(), "未选择的可信书签必须保留");
    let checked = home.check()?;
    assert_rebuild_receipt(&checked, &report, draft)?;
    let mut both = approved;
    both["records"]["bookmarks"] = source["records"]["bookmarks"].clone();
    restore_bookmarks(&home, &checked, both)
}
