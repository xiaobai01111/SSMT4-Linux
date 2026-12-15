//! 展示资格只来自本轮报告，磁盘缓存的旧字段和文本不能直接决定操作。
use super::{Value, json, project};

// 用完整报告调用展示投影，确保测试包含清除旧操作和汇总状态两个步骤。
fn projected(row: &Value) -> Value {
    let mut report = json!({"items":[row],"mode":"normal"});
    project(&mut report);
    report["items"][0].take()
}

fn assert_absent(item: &Value, key: &str) {
    assert!(item.as_object().is_some_and(|fields| !fields.contains_key(key)), "{item}");
}

#[test]
fn browser_targets_must_be_current_trusted_keys() {
    let digest = "a".repeat(64);
    // 草稿的角色包含游戏标识，与书签的整来源角色不同。
    let pending = json!({"kind":"browser-draft","key":format!("{digest}:game:demo"),"state":"runtime-pending",
        "source":"trusted","generation":1,"actions":[],"reason":"dataRecovery.reason.browserSourceRecheck"});
    assert_eq!(projected(&pending)["browserSource"], digest);
    // 带回执、可写方向和错误来源的行即使含有旧标记，也不能发起复查。
    for (field, value) in [
        ("source", json!("backup")),
        ("generation", json!(0)),
        ("actions", json!(["accept"])),
        ("receiptGroup", json!("old")),
        ("receiptState", json!("conflict")),
        ("reason", json!("unknown")),
        ("key", json!(format!("{digest}:other"))),
        ("key", json!(format!("{digest}:game:demo/1"))),
        ("key", json!(format!("{digest}!preview"))),
        ("kind", json!("browser-bookmarks")),
    ] {
        let mut invalid = pending.clone();
        invalid["browserSource"] = json!(digest);
        invalid[field] = value;
        assert_absent(&projected(&invalid), "browserSource");
    }
    // 独占维护会话中不允许窗口自行重读。
    let mut offline = json!({"offlineBrowser":true,"items":[pending]});
    project(&mut offline);
    assert_absent(&offline["items"][0], "browserSource");
}

#[test]
fn previous_browser_failures_use_the_same_review_target_as_new_reports() {
    let digest = "a".repeat(64);
    // 新报告直接给原因码，旧版原始文本仅在宿主兼容。
    for (legacy, code) in [
        ("Chromium 用户数据格式无法完整校验，原件未修改", "dataRecovery.reason.browserSourceUnreadable"),
        ("书签包含带凭据的地址；需重新配置，原件未修改", "dataRecovery.reason.browserSourceBookmarkCredentials"),
    ] {
        for reason in [legacy, code] {
            let row = json!({"kind":"browser-bookmarks","key":digest,"state":"unavailable",
                "source":"trusted","generation":1,"actions":[],"reason":reason});
            let item = projected(&row);
            assert_eq!(item["browserSource"], digest);
            assert_eq!(item["reason"], code);
        }
    }
}

#[test]
fn verify_game_requires_a_canonical_installation_and_preserves_i64() {
    // 末位数字无法用 JS number 精确表达。
    let target = json!({"game":"fixture","job":"9223372036854775807"});
    let mut item = json!({"kind":"installed-game","source":"trusted","key":"fixture/9223372036854775807",
        "state":"unavailable","verifyGame":{"game":"old","job":"1"}});
    assert_eq!(projected(&item)["verifyGame"], target);
    // 旧式记录没有来源字段，仍可只读核验，但错误身份或可修复证据不提供本入口。
    let removed = item.as_object_mut().and_then(|fields| fields.remove("source"));
    assert_eq!(removed, Some(json!("trusted")));
    assert_eq!(projected(&item)["verifyGame"], target);
    for (key, value) in [
        ("key", json!("fixture/9223372036854775808")),
        ("key", json!("fixture/01")),
        ("key", json!("*")),
        ("key", json!("fixture/1/2")),
        ("kind", json!("installed-component")),
        ("state", json!("consistent")),
        ("source", json!("backup")),
        ("repairableGameEvidence", json!(true)),
    ] {
        // 非规范标识不能保留缓存中上一轮的目标。
        let mut invalid = item.clone();
        invalid[key] = value;
        assert_absent(&projected(&invalid), "verifyGame");
    }
}

#[test]
fn report_health_includes_pending_work_and_excludes_legacy_credentials() {
    // 缓存携带未经验证的健康值和可写凭据项，均需按本轮协议重投影。
    let mut report = json!({"mode":"normal","consistency":"healthy","items":[
        {"kind":"credential","state":"unavailable","actions":["restore"]}]});
    project(&mut report);
    assert_eq!(report["consistency"], "empty");
    assert_eq!(report["items"][0]["state"], "excluded");
    assert_eq!(report["items"][0]["actions"], json!([]));
    assert_eq!(report["items"][0]["reason"], "dataRecovery.reason.credentialExcluded");
    // 空档案、正常、部分未核验、等待、异常、待办按实际优先级叠加。
    for (key, value, expected) in [
        ("items", json!([{"state":"consistent"}]), "healthy"),
        ("planProgress", json!({"phase":"settled","items":[{"privateFieldsUnverified":true}]}), "partialPrivate"),
        ("items", json!([{"kind":"browser","generation":0,"state":"runtime-pending","actions":[]}]), "waiting"),
        ("items", json!([{"state":"runtime-pending","reason":"dataRecovery.reason.resourceBusy"}]), "waiting"),
        ("items", json!([{"state":"consistent","receiptState":"conflict"}]), "attention"),
        ("items", json!([]), "partialPrivate"),
        ("rebuild", json!({}), "attention"),
        ("pending", json!(true), "pendingPlan"),
    ] {
        report[key] = value;
        project(&mut report);
        assert_eq!(report["consistency"], expected);
    }
}
