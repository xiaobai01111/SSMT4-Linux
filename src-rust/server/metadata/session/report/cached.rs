//! 旧检查报告以 JSON 留在恢复库。只在读缓存时核实其选择含义，
//! 不改原始记录，也不把展示结果当成新一轮发布许可。
use crate::server::game_install::installed_metadata::recovery as game;
use crate::server::metadata::{browser, business_db, configuration, game_archive, groups, invalid, objects, personal};
use serde_json::Value;
use std::io;

fn damaged() -> io::Error {
    invalid("已保存的恢复报告无效，请重新校验")
}

pub(super) fn validate(report: &mut Value) -> io::Result<()> {
    let items = report.get_mut("items").and_then(Value::as_array_mut).ok_or_else(damaged)?;
    for row in items {
        let kind = row["kind"].as_str().ok_or_else(damaged)?;
        source(row, kind)?;
        receipt(row)?;
        // 旧报告保存原始文案。转换只适用于浏览器域，其他域的同名文案保持原样。
        if (kind == "browser" || browser::is_kind(kind)) && row["reason"] == "Chromium 档案须离线核对" {
            row["reason"] = browser::OFFLINE_REQUIRED.into();
        }
    }
    let database = &report["rebuild"];
    if !database.is_null() && !database["schemaOnly"].is_boolean() {
        return Err(damaged());
    }
    preview(database, database_choice)?;
    preview(&report["browserProfileRebuild"], browser_choice)
}

fn valid_id(id: &Value) -> bool {
    id.as_str().is_some_and(objects::valid)
}

fn source(row: &Value, kind: &str) -> io::Result<()> {
    let Some(source) = row.get("source") else { return Ok(()) };
    let allowed = match source.as_str() {
        Some("trusted" | "backup") => return Ok(()),
        Some("previous") => previous(row, kind),
        Some(configuration::full_backup::SOURCE) => whole_file(row, kind),
        _ => false,
    };
    // 旧代和整文件备份只允许还原，不许将其包装为接受现场的授权。
    let restore = row["actions"].as_array().is_some_and(|actions| matches!(actions.as_slice(), [action] if action == "restore"));
    if !allowed || !restore || !valid_id(&row["id"]) {
        return Err(damaged());
    }
    Ok(())
}

fn previous(row: &Value, kind: &str) -> bool {
    // 代次还要在页面上准确表示，不能在跨语言转换时被舍入。
    let generation = row["generation"].as_u64().is_some_and(|n| (2..=9_007_199_254_740_991).contains(&n));
    (configuration::is_kind(kind) || kind == personal::PROFILE) && generation && row["fields"].is_array()
}

fn whole_file(row: &Value, kind: &str) -> bool {
    // 整文件恢复不允许携带可选择的私有字段或重新配置项。
    let empty = |list: &Value| list.as_array().is_some_and(Vec::is_empty);
    let no_configuration = row.get("needsConfiguration").is_none_or(empty);
    kind == configuration::HOME
        && row["key"] == configuration::HOME_KEY
        && row["state"] == "corrupted"
        && empty(&row["fields"])
        && no_configuration
}

fn receipt(row: &Value) -> io::Result<()> {
    // 安装修复和保存组必须对应当前可信头。历史或备份候选没有这两类凭据。
    if let Some(available) = row.get("repairableGameEvidence") {
        let target = row["key"].as_str().is_some_and(|key| game_archive::target_key(key).is_ok());
        if available != true || row["kind"] != game::KIND || row["source"] != "trusted" || !valid_id(&row["id"]) || !target {
            return Err(damaged());
        }
    }
    if row["receiptGroup"].is_null() && row["receiptState"].is_null() {
        return Ok(());
    }
    let known = matches!(row["receiptState"].as_str(), Some(groups::AWAITING_CHECK | groups::CONFLICT | groups::UNAVAILABLE));
    if !known || row["source"] != "trusted" || !valid_id(&row["receiptGroup"]) {
        return Err(damaged());
    }
    Ok(())
}

fn preview(value: &Value, allowed: fn(&Value) -> bool) -> io::Result<()> {
    // 未提供预览不表示预览可用；只核对已有清单，授权时还会比对实时报告。
    if value.is_null() {
        return Ok(());
    }
    // 缺失阻断字段不能视为无阻断，后者必须由宿主明确写为 null。
    let blocker = value.get("blocker").ok_or_else(damaged)?;
    if !blocker.is_null() && !blocker.is_string() {
        return Err(damaged());
    }
    let items = value["items"].as_array().ok_or_else(damaged)?;
    if !items.iter().all(allowed) {
        return Err(damaged());
    }
    Ok(())
}

fn database_choice(row: &Value) -> bool {
    // 老版本清单也须有可展示的业务键和重新配置列表，避免把缺失误读成空列表。
    let valid_text = ["reason", "game"].iter().all(|field| row.get(field).is_none_or(Value::is_string));
    let lists = row["needsConfiguration"].is_array() && row.get("runtimeRefs").is_none_or(Value::is_array);
    if !row["kind"].is_string() || !row["key"].is_string() || !valid_text || !lists {
        return false;
    }
    let status = row["status"].as_str();
    let dependency = row.get("requires");
    let Some(id) = row.get("id") else {
        return matches!(status, Some("trusted" | "original" | "unavailable" | "archive")) && dependency.is_none();
    };
    // 数据库结构不允许单独选择，依赖也只能引用可提交的摘要。
    matches!(status, Some("trusted" | "original")) && row["kind"] != business_db::KIND && valid_id(id) && dependency.is_none_or(valid_id)
}

fn browser_choice(row: &Value) -> bool {
    // 当前来源不可用时只保留原因，禁止把空来源当作可选项。
    let Some(kind) = row["kind"].as_str() else { return false };
    let Some(origin) = row.get("origin") else { return false };
    let reason = row.get("reason");
    if (!origin.is_null() && !origin.is_string()) || reason.is_some_and(|text| !text.is_string()) {
        return false;
    }
    if let Some(id) = row.get("id") {
        return valid_id(id) && browser::is_kind(kind) && origin.is_string();
    }
    (kind == "browser" || browser::is_kind(kind)) && reason.and_then(Value::as_str).is_some_and(|text| !text.is_empty())
}
