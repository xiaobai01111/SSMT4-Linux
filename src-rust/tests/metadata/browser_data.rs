//! 通过真实会话验证来源隔离、字段级编辑、旧档案迁移和重启后的回读。
use super::{LOOPBACK, Result, Session, browser_home, key, records};
use anyhow::Context;
use serde_json::{Value, json};

const PREFS: &str = "mod-preferences";
const LINKS: &str = "bookmarks";

// 同时核对进程退出和可信回执。已落盘但未完成保护的结果不能按全成功处理。
pub(super) fn dispatch(session: &Session<'_>, role: &str, edit: Value) -> Result<Value> {
    let id = session.hello["sessionId"].as_str().context("missing session")?;
    let request = json!({"role":role, "edit":edit});
    let receipt = session.home.ok(&["ui-metadata", "browser-data", id, LOOPBACK], Some(&request))?;
    let reply: Value = serde_json::from_slice(&receipt.stdout)?;
    assert_ne!(reply["unprotected"], true);
    Ok(reply)
}

#[test]
fn partial_edit_never_changes_import_or_accepts_a_stale_form() -> Result {
    let home = browser_home()?;
    let live = Session::normal(&home, LOOPBACK)?;
    let original = records("legacy");
    live.verify_start(&original)?;
    // 首次使用没有自动启用记录，用户关闭后再修改显示项。
    let defaults = dispatch(&live, PREFS, Value::Null)?["value"].clone();
    assert_eq!(defaults["autoEnableOnImport"], true);
    let off = json!({"expected":defaults,"patch":{"autoEnableOnImport":false}});
    let saved = dispatch(&live, PREFS, off)?["value"].clone();
    let edit = |expected: &Value| json!({"expected":expected,"patch":{"showModDetails":false}});
    // 模拟另一窗口保留旧的开关值，必须刷新后才允许继续编辑。
    assert_eq!(dispatch(&live, PREFS, edit(&defaults))?["rejected"], "changed");
    let actual = dispatch(&live, PREFS, edit(&saved))?["value"].clone();
    assert_eq!(actual["showModDetails"], false);
    assert_eq!(actual["autoEnableOnImport"], false);
    // 两个字段不能借一个界面开关提交。拒绝后记录及可信代次不动。
    let multiple = json!({"expected":actual,"patch":{"showModDetails":true,"autoEnableOnImport":true}});
    let id = live.hello["sessionId"].as_str().context("missing session")?;
    let invalid = json!({"role":PREFS,"edit":multiple});
    let blocked = home.run(&["ui-metadata", "browser-data", id, LOOPBACK], Some(&invalid))?;
    assert!(!blocked.status.success());
    // 重启时 Chromium 仍报告迁移前的值，不能覆盖正式值或生成额外代次。
    let head = home.head_versions("browser-mod-preferences", &key(LOOPBACK))?;
    live.finish(Some(&original))?;
    let reopened = Session::normal(&home, LOOPBACK)?;
    reopened.verify_start(&original)?;
    assert_eq!(dispatch(&reopened, PREFS, Value::Null)?["value"], actual);
    assert_eq!(home.head_versions("browser-mod-preferences", &key(LOOPBACK))?, head);
    let reset = json!({"expected":actual,"reset":true});
    assert_eq!(dispatch(&reopened, PREFS, reset)?["value"], defaults);
    reopened.finish(Some(&original))
}

#[test]
fn native_bookmarks_keep_ids_and_ignore_retired_browser_values() -> Result {
    let home = browser_home()?;
    let live = Session::normal(&home, LOOPBACK)?;
    let original = records("legacy");
    live.verify_start(&original)?;
    // 首次写入继承旧书签 ID，并由后端规范化新地址。
    let legacy = &original["records"][LINKS]["links"][0];
    let add = json!({"next":{"name":" Second ","url":"https://EXAMPLE.ORG"}});
    let saved = dispatch(&live, LINKS, add.clone())?["value"].clone();
    assert_eq!(&saved[0], legacy);
    assert_eq!(saved[1], json!({"id":2,"name":"Second","url":"https://example.org/"}));
    assert_eq!(dispatch(&live, LINKS, add.clone())?["rejected"], "duplicate");
    let update = json!({"previous":legacy,"next":{"name":"New","url":legacy["url"]}});
    let edited = dispatch(&live, LINKS, update)?["value"].clone();
    assert_eq!(edited[0]["id"], legacy["id"]);
    assert_eq!(edited[0]["name"], "New");
    assert_eq!(dispatch(&live, LINKS, json!({"previous":legacy}))?["rejected"], "changed");
    dispatch(&live, LINKS, json!({"previous":saved[1]}))?;
    live.finish(Some(&original))?;
    let reopened = Session::normal(&home, LOOPBACK)?;
    reopened.verify_start(&original)?;
    // 删除最后一项后跨会话新增，已使用的 ID 不应再次分配。
    let again = dispatch(&reopened, LINKS, add)?["value"].clone();
    assert_eq!(again[0], edited[0]);
    assert_eq!(again[1]["id"], 3);
    reopened.finish(Some(&original))
}
