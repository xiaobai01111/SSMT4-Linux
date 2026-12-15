//! 存储仅供展示的检查回执；读取时重挂时间和待办状态，不泄露现场指纹或恢复值。
mod assessment;
mod cached;
pub(in crate::server::metadata) mod repair;

use super::super::{
    Snapshot,
    fixed::{self, Store},
    game_archive::BINDINGS,
    plan, resources, roots,
    scan::{self, Report, save, state},
    sql,
};
use crate::server::filesystem::locations;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

const OFFLINE_BROWSER: &str = "offlineBrowser";

fn envelope(store: Option<&Store>, value: &mut Value) -> io::Result<()> {
    // 固定路径打不开时仅展示目录提示，不从该路径重新打开未验证的索引。
    let path = fixed::path().unwrap_or_else(|_| PathBuf::from("~/.SSMT4-Linux/Metadata"));
    // 回执携带的是展示位置，不把路径作为下一次恢复操作的授权。
    value["directory"] = json!(path);
    // 旧回执可能在准备计划前生成；这里只刷新会话状态，不重新认可任何业务值。
    for field in ["startedAt", "closedAt", "interrupted", "clean", "sessionId"] {
        let stored = store.map(|s| state::<Value>(&s.db, field)).transpose()?.flatten();
        value[field] = stored.unwrap_or(Value::Null);
    }
    Ok(())
}

// 步骤与最终回执只在各自的事务里维护。不把逐项清单复制到可能长期过期的检查缓存。
fn with_plan(store: Option<&Store>, mut value: Value) -> io::Result<Value> {
    if let Some(fields) = value.as_object_mut() {
        // 内部绑定已用于生成缓存，不能随展示回执返回给调用方。
        let _removed_binding = fields.remove(BINDINGS);
    }
    let progress = store.map(|s| plan::progress(&s.db)).transpose()?.flatten();
    value["pending"] = json!(progress.as_ref().is_some_and(plan::Progress::pending));
    // 与当前待办一起重算，避免缓存报告或窗口提示改变后台复查资格。
    value["resourcePending"] = json!(retry_resources(&value));
    value["planProgress"] = serde_json::to_value(progress)?;
    // 明细只来自结算状态，不复制进供诊断使用的检查缓存。
    for field in ["rebuiltAt", "browserProfileRebuiltAt"] {
        value[field] = Value::Null;
    }
    if let Some(store) = store {
        use super::super::rebuild_receipt::Domain;
        Domain::Database.display(&store.db, &mut value)?;
        Domain::Browser.display(&store.db, &mut value)?;
    }
    assessment::project(&mut value);
    Ok(value)
}

// 真正的恢复异常、待执行计划和独占浏览器证据都必须等待用户操作。
fn retry_resources(value: &Value) -> bool {
    value["mode"] == "normal" && value["pending"] == false && value[OFFLINE_BROWSER] != true && busy_scope(value).is_some()
}

pub(in crate::server::metadata) fn disabled(reason: &str) -> io::Result<Value> {
    // 恢复库无法安全打开时，受限页仍可显示原因，但此项没有任何操作权限。
    let mut value = json!({
        "reportId": "", "mode": "recovery",
        "items": [{"id": "repository", "kind": "metadata", "key": "index", "state": "unavailable",
                   "fields": [], "generation": 0, "actions": [], "reason": reason, "source": "trusted"}]
    });
    if let Err(error) = locations::check_observed_roots()
        && let Some(reason) = crate::UiIssue::from_io(&error).and_then(crate::UiIssue::volume_reason)
    {
        value["items"].as_array_mut().expect("静态报告项目列表").push(json!({
            "id":"layout", "kind":"layout", "key":"active", "state":"unavailable",
            "fields":[], "generation":0, "actions":[], "reason":reason, "source":"trusted"
        }));
    }
    envelope(None, &mut value)?;
    with_plan(None, value)
}

fn display(store: &Store, report: &Report) -> io::Result<Value> {
    let mode = if report.recovery() { "recovery" } else { "normal" };
    let mut value = json!({"reportId": report.id, "items": report.rows, "mode": mode});
    let bindings = report.rows.iter().filter_map(|row| row.game_evidence.as_ref().map(|binding| (&row.key, binding)));
    let bindings = bindings.collect::<std::collections::BTreeMap<_, _>>();
    if !bindings.is_empty() {
        value[BINDINGS] = json!(bindings);
    }
    if let Some(preview) = &report.rebuild {
        value["rebuild"] = json!(preview);
    }
    if let Some(preview) = &report.browser_profile_rebuild {
        value["browserProfileRebuild"] = json!(preview);
    }
    envelope(Some(store), &mut value)?;
    Ok(value)
}

// 只探测原来受影响的锁。根锁持续占用时，状态查询不反复读取整份现场。
pub(in crate::server::metadata) fn refresh_busy(
    store: &Store,
    cached: &Value,
    capture: impl FnOnce(bool) -> io::Result<Snapshot>,
) -> io::Result<Option<Value>> {
    // 独占浏览器证据只能被下一次显式检查替换，资源状态轮询不能复用在线读数覆盖它。
    if cached[OFFLINE_BROWSER] == true {
        return Ok(None);
    }
    let Some(program_only) = busy_scope(cached) else { return Ok(None) };
    locations::observe(|exclusive| {
        if roots().is_ok_and(|(data, _)| resources::lock_still_busy(&data, program_only)) {
            return Ok(None);
        }
        let mut snapshot = capture(exclusive)?;
        carry_failures(&mut snapshot, cached);
        replace_cached(store, cached, &scan::build(store, snapshot)?)
    })
}

// 根锁争用会产生多个等待行；只有等待全部局限于程序来源时才探测子目录。
fn busy_scope(cached: &Value) -> Option<bool> {
    let mut pending =
        cached["items"].as_array()?.iter().filter(|row| row["state"] == "runtime-pending" && row["reason"] == resources::BUSY_REASON);
    let first = pending.next()?;
    Some(first["kind"] == resources::PROGRAM && pending.all(|row| row["kind"] == resources::PROGRAM))
}

// 引导和计划错误属于本轮回执；只读观察不能代替这两项操作判定成功。
pub(in crate::server::metadata) fn carry_failures(snapshot: &mut Snapshot, cached: &Value) {
    for row in cached["items"].as_array().into_iter().flatten() {
        if let (Some(kind @ ("bootstrap" | "recovery-plan")), Some(key), Some(reason)) =
            (row["kind"].as_str(), row["key"].as_str(), row["reason"].as_str())
        {
            snapshot.issues.push((kind.into(), key.into(), reason.into()));
        }
    }
}

// 先校验后写入期间可能有更新的诊断；只替换本轮从中重查的回执，不修改可信头。
fn replace_cached(store: &Store, cached: &Value, report: &Report) -> io::Result<Option<Value>> {
    let value = display(store, report)?;
    let sql_text = "UPDATE state SET value=?1 WHERE name='report' AND json_extract(value,'$.reportId')=?2";
    let replaced = store.db.execute(sql_text, (serde_json::to_string(&value)?, cached["reportId"].as_str())).map_err(sql)?;
    if replaced == 0 {
        return current(store);
    }
    with_plan(Some(store), value).map(Some)
}

pub(in crate::server::metadata) fn publish(store: &mut Store, report: &Report) -> io::Result<Value> {
    let value = display(store, report)?;
    // 更新的是最近检查结果，不切换可信头；备份候选不改活动项的结果。
    let tx = store.db.transaction().map_err(sql)?;
    stage_results(&tx, report.rows.iter().filter(|r| r.source == "trusted" && !r.resource_pending()), Some(&value))?;
    let committed = tx.commit();
    committed.map_err(sql)?;
    with_plan(Some(store), value)
}

pub(in crate::server::metadata) fn publish_browser_source(
    store: &mut Store,
    report: &Report,
    commit: impl FnOnce(&mut Store, &Value) -> io::Result<()>,
) -> io::Result<Value> {
    let value = display(store, report)?;
    let () = commit(store, &value)?;
    with_plan(Some(store), value)
}

/// 保存可重新确认的检查结果，不碰可信头、回执或待办内容。
pub(in crate::server::metadata) fn publish_browser_offline(store: &Store, report: &Report) -> io::Result<Value> {
    let mut value = display(store, report)?;
    value[OFFLINE_BROWSER] = json!(true);
    save(&store.db, "report", &value)?;
    with_plan(Some(store), value)
}

pub(in crate::server::metadata) fn browser_offline_report(store: &Store) -> io::Result<bool> {
    // 只读标记，不为普通计划反序列化或复制完整报告。
    let query = "SELECT EXISTS(SELECT 1 FROM state WHERE name='report' AND json_extract(value, '$.offlineBrowser')=1)";
    let marked = store.db.query_row(query, [], |row| row.get(0)).map_err(sql)?;
    Ok(marked)
}

fn stage_results<'a>(
    tx: &rusqlite::Transaction<'_>,
    rows: impl Iterator<Item = &'a scan::Row>,
    report: Option<&Value>,
) -> io::Result<usize> {
    // 行状态与展示回执一起落库，读者不会看到仅更新了一半的检查。
    let mut update = tx.prepare("UPDATE heads SET result=?1 WHERE kind=?2 AND key=?3 AND result IS NOT ?1").map_err(sql)?;
    let mut updated = 0;
    for row in rows {
        let changed = update.execute((&row.state, &row.kind, &row.key)).map_err(sql)?;
        updated += changed;
    }
    if let Some(value) = report {
        save(tx, "report", value)?;
    }
    Ok(updated)
}

/// 读取现有展示回执；只有命令入口负责判断是否复查暂不可用的源。
pub(in crate::server::metadata) fn current(store: &Store) -> io::Result<Option<Value>> {
    let Some(mut value) = state(&store.db, "report")? else {
        return Ok(None);
    };
    cached::validate(&mut value)?;
    envelope(Some(store), &mut value)?;
    with_plan(Some(store), value).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_normal_reports_without_plans_retry_busy_resources() -> io::Result<()> {
        let busy = json!({"state":"runtime-pending","reason":resources::BUSY_REASON});
        let report = json!({"mode":"normal","pending":false,"items":[busy]});
        assert_eq!(with_plan(None, report.clone())?["resourcePending"], true);
        // 报告中的锁等待行仍然存在，新增待办或恢复异常都应暂停自动核对。
        for (key, value) in [("mode", json!("recovery")), ("pending", json!(true)), (OFFLINE_BROWSER, json!(true))] {
            let mut blocked = report.clone();
            blocked[key] = value;
            assert!(!retry_resources(&blocked));
        }
        // 运行组件和浏览器来源也可能等待，但不能借用资源锁的定时器。
        let mut other = report;
        other["items"][0]["state"] = json!("unavailable");
        assert!(!retry_resources(&other));
        other["items"][0] = json!({"state":"runtime-pending","reason":"other"});
        assert!(!retry_resources(&other));
        Ok(())
    }
}
