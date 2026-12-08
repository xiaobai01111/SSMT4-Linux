//! 专用复核不进入启动流程，不分派待办、结算保存回执或领用新档案。
use super::{Observation, Store, browser, locations, required, session};
use serde_json::{Value, json};
use std::io;

pub(super) fn run() -> io::Result<Value> {
    let result = locations::observe(|exclusive| {
        let mut store = required()?;
        let source = Observation { browser_available: true, exclusive };
        browser::archive_check(&mut store, |store, profile| publish(&source, store, profile))
    });
    match result {
        Ok(value) => Ok(value),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(json!({"outcome": "busy"})),
        Err(error) => {
            // 错误正文可能包含私有位置；只记录失败类别。
            log::debug!("浏览器离线检查不可用：{}", error.kind());
            Ok(json!({"outcome": "unavailable"}))
        }
    }
}

fn publish(source: &Observation, store: &Store, profile: &browser::Profile) -> io::Result<Value> {
    let report = source.snapshot(store)?;
    // 非浏览器行不能证明档案已经实际打开并参与比对。
    if !browser::attempted() || !report.rows.iter().any(|row| is_browser(&row.kind)) {
        return Ok(json!({"outcome": "unavailable"}));
    }
    // 采集成功不能单独授权发布；还需确认回读期间档案未被替换。
    profile.verify_handoff()?;
    let partial = report.snapshot.issues.iter().any(|(kind, _, _)| is_browser(kind));
    let report = session::publish_browser_offline(store, &report)?;
    Ok(json!({"outcome": if partial { "partial" } else { "checked" }, "report": report}))
}

fn is_browser(kind: &str) -> bool {
    kind == "browser" || browser::is_kind(kind)
}
