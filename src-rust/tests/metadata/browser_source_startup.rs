//! 历史来源可以主动读出差异，但不会继承当前来源的写入和回执结算权限。
use super::{Home, KIND, LOOPBACK, Result, STATIC, Session, assert_pending, bookmark, browser_home, key, records, seed_origin};
use anyhow::Context;
use serde_json::{Value, json};

fn store_legacy_report(home: &Home, report: &Value, digest: &str) -> Result {
    // 只改已安装版本的提示文案，保留相同的报告 ID 和原登记摘要。
    let mut legacy = report.clone();
    let legacy_row = legacy["items"]
        .as_array_mut()
        .and_then(|items| items.iter_mut().find(|row| row["kind"] == KIND && row["key"] == digest))
        .context("missing legacy source row")?;
    legacy_row["reason"] = json!("无法在已登记的 Chromium 档案与来源中核对数据");
    let index = rusqlite::Connection::open_with_flags(home.metadata().join("index.sqlite3"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?;
    let changed = index.execute("UPDATE state SET value=? WHERE name='report'", [legacy.to_string()])?;
    assert_eq!(changed, 1);
    Ok(())
}

#[test]
fn historical_source_check_preserves_unreadable_values_and_rechecks_changes_after_restart() -> Result {
    let home = browser_home()?;
    // 第一轮在回环来源建立可信书签，下一轮只允许静态来源在线握手。
    let original = records("trusted historical");
    seed_origin(&home, LOOPBACK, (&original, &original))?;
    let live = Session::normal(&home, STATIC)?;
    let active = records("active static");
    live.verify_start(&active)?;
    let status = || home.json(&["ui-metadata", "status"]);
    let before = status()?;
    let digest = key(LOOPBACK);
    let id = live.hello["sessionId"].as_str().context("missing session")?;
    let request = |action, report: &Value, input| -> Result<Value> {
        let report = report["reportId"].as_str().context("missing report ID")?;
        let output = home.ok(&["ui-metadata", action, id, &digest, report], input)?;
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let target = "browser-source-target";
    let result = "browser-source-result";
    assert_eq!(bookmark(&before, LOOPBACK)["reason"], "dataRecovery.reason.browserSourceUnobserved");
    let origin = request(target, &before, None)?;
    assert_eq!(origin, json!({"origin":LOOPBACK}));

    assert_eq!(bookmark(&before, LOOPBACK)["browserSource"], digest);
    store_legacy_report(&home, &before, &digest)?;
    // 旧回执只在显示时迁移。执行入口仍核对原缓存及当前真实观测。
    let legacy = status()?;
    assert_eq!(bookmark(&legacy, LOOPBACK)["reason"], "dataRecovery.reason.browserSourceNeedsRecheck");
    assert_eq!(bookmark(&legacy, LOOPBACK)["browserSource"], digest);
    let origin = request(target, &before, None)?;
    assert_eq!(origin, json!({"origin":LOOPBACK}));
    let report_id = before["reportId"].as_str().context("missing report ID")?;
    // 只有报告内的精确来源摘要可请求历史读数，邻近端口也不能替换。
    let wrong = key("http://127.0.0.1:4174");
    assert_eq!(home.json(&["ui-metadata", target, id, &wrong, report_id])?, json!({"outcome":"unavailable"}));

    let trusted = home.head_versions(KIND, &digest)?;
    let changed = records("real historical difference");
    // 不完整读数没有书签值，此时必须保留原来版本而不能推断删除。
    let incomplete = json!({"records":{},"unreadable":["mod-preferences"],"credentials":[]});
    let partial = request(result, &before, Some(&incomplete))?;
    assert_eq!(partial["outcome"], "partial");
    assert_eq!(bookmark(&partial["report"], LOOPBACK)["state"], "unavailable");
    assert_eq!(bookmark(&partial["report"], LOOPBACK)["reason"], "dataRecovery.reason.browserSourceUnreadable");
    assert_eq!(bookmark(&partial["report"], LOOPBACK)["browserSource"], digest);
    assert_eq!(bookmark(&partial["report"], LOOPBACK)["actions"], json!([]));
    // 部分报告也推进报告 ID；旧确认不能覆盖更新的结果。
    let stale = request(result, &before, Some(&changed))?;
    assert_eq!(stale, json!({"outcome":"unavailable"}));
    assert_eq!(status()?["reportId"], partial["report"]["reportId"]);

    // 同一可信头下的真实差异可以提方案，但核对本身不推进代次。
    let checked = request(result, &partial["report"], Some(&changed))?;
    assert_eq!(checked["outcome"], "checked");
    assert_eq!(bookmark(&checked["report"], LOOPBACK)["state"], "changed");
    assert_eq!(bookmark(&checked["report"], LOOPBACK)["actions"], json!(["restore", "accept"]));
    assert_eq!(home.head_versions(KIND, &digest)?, trusted);
    assert!(!home.0.path().join("browser-requests").exists());
    live.finish(Some(&active))?;

    let restarted = Session::normal(&home, STATIC)?;
    restarted.verify_start(&active)?;
    // 重启后需要重新取证，旧在线读数不能当成当前现场。
    let refreshed = status()?;
    assert_pending(&refreshed, LOOPBACK);
    assert_eq!(bookmark(&refreshed, LOOPBACK)["reason"], "dataRecovery.reason.browserSourceRecheck");
    assert!(!home.0.path().join("browser-requests").exists());
    let report_id = refreshed["reportId"].as_str().context("missing refreshed report ID")?;
    let session = restarted.hello["sessionId"].as_str().context("missing restarted session")?;
    // 在线来源未提供历史数据时提示离线校验，不自动启动另一个进程。
    let empty = json!({"records":{},"unreadable":[],"credentials":[]});
    let response = home.ok(&["ui-metadata", result, session, &digest, report_id], Some(&empty))?;
    let reset: Value = serde_json::from_slice(&response.stdout)?;
    assert_eq!(reset["outcome"], "partial");
    assert_eq!(bookmark(&reset["report"], LOOPBACK)["reason"], "dataRecovery.reason.browserOfflineRequired");
    assert_eq!(bookmark(&reset["report"], LOOPBACK)["browserOffline"], true);
    let reset_row = bookmark(&reset["report"], LOOPBACK);
    assert!(reset_row.as_object().is_some_and(|fields| !fields.contains_key("browserSource")));
    assert_eq!(bookmark(&reset["report"], LOOPBACK)["actions"], json!([]));
    assert_eq!(home.head_versions(KIND, &digest)?, trusted);
    restarted.finish(None)
}

#[test]
fn historical_source_check_does_not_settle_a_matching_browser_receipt() -> Result {
    let home = browser_home()?;
    let original = records("trusted");
    let written = records("browser write before interruption");
    let prior = Session::normal(&home, LOOPBACK)?;
    prior.verify_start(&original)?;
    let old_session = prior.hello["sessionId"].as_str().context("missing prior session")?;
    // 用实际写入意图制造未结算回执，不能直接把任意 ID 填入索引。
    let prepared = home.ok(
        &["ui-metadata", "browser-prepare", old_session, LOOPBACK],
        Some(&json!({"role":"bookmarks","before":original["records"]["bookmarks"],"after":written["records"]["bookmarks"]})),
    )?;
    let prepared: Value = serde_json::from_slice(&prepared.stdout)?;
    let receipt = prepared["change"].as_str().context("missing browser receipt")?;
    prior.finish(None)?;

    let current = Session::normal(&home, STATIC)?;
    current.verify_start(&records("current"))?;
    let session = current.hello["sessionId"].as_str().context("missing active session")?;
    let report = home.json(&["ui-metadata", "status"])?;
    let report_id = report["reportId"].as_str().context("missing active report")?;
    let digest = key(LOOPBACK);
    let before = home.head_versions(KIND, &digest)?;
    // 历史来源即使返回与回执相同的内容，也没有该来源的结算权。
    let result = home.ok(&["ui-metadata", "browser-source-result", session, &digest, report_id], Some(&written))?;
    let checked: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(checked["outcome"], "checked");
    let difference = bookmark(&checked["report"], LOOPBACK);
    assert_eq!(difference["state"], "changed");
    assert_eq!(difference["receiptState"], "awaitingCheck");
    assert_eq!(difference["actions"], json!([]));
    assert_eq!(home.head_versions(KIND, &digest)?, before);
    // 不仅可信代次不动，原回执本身也必须保留供对应会话核验。
    let retained: String = home.index()?.query_row("SELECT id FROM receipts WHERE kind=?1 AND key=?2", (KIND, digest), |r| r.get(0))?;
    assert_eq!(retained, receipt);
    current.finish(None)
}
