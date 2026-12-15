//! 桌面选择的来源、已检测提交和本地账本在 Rust 中一起核验。完整预览只作为同一窗口的确认凭据回传。
use super::*;
use serde_json::{Value, json};
use std::io::{Read, Write};

// 只有恢复旧票据才额外读取游戏文件，普通离线打开只查询已登记的版本。
fn snapshot(preview: Value) -> io::Result<(Value, Option<Store>)> {
    let (mut state, store) = desktop_snapshot()?;
    state["local"] = state["local"]["resources"].take();
    state["missing"] = json!(state["missing"] == true);
    attach(&mut state, preview);
    if let Some(store) = &store
        && state["preview"].is_object()
        && (!preview::matches_games(store, &state["preview"])? || !super::super::runtime::matches_selection(&state["preview"])?)
    {
        attach(&mut state, Value::Null);
    }
    Ok((state, store))
}

// 只有来源和本机版本都没变的预览才可继续展示或发布，资源目录消失时一律撤销。
fn attach(state: &mut Value, preview: Value) {
    // 清除旧选择，来源或版本失效后不会继续指向上一次确认的镜像。
    if let Some(fields) = state.as_object_mut() {
        fields.retain(|key, _| key != "selected");
    }
    state["preview"] = Value::Null;
    if !preview.is_object() || state["missing"] == true || preview["package"]["resources"] != state["local"] {
        return;
    }
    let Some(sources) = state["sources"].as_array() else { return };
    if let Some(source) = sources.iter().find(|source| source["key"] == preview["origin"]) {
        state["selected"] = source["id"].clone();
        state["preview"] = preview;
    }
}

fn check(state: &mut Value, store: Option<Store>, id: Option<&str>) -> io::Result<()> {
    if state["missing"] == true {
        return Ok(());
    }
    let sources = state["sources"].as_array().ok_or_else(usage)?;
    if sources.is_empty() {
        state["log"] = json!(["WARNING", "no_sources", "没有可用来源，跳过资源检测"]);
        return Ok(());
    }
    // 未指定时遵从来源顺序。选中的来源已移除时不自动改用另一仓库。
    let current = sources.iter().find(|source| id.is_none_or(|id| source["id"] == id));
    let Some(source) = current else {
        state["error"] = json!("资源来源已变更，请重新检测。");
        state["errorCode"] = json!("RESOURCE_SOURCE_CHANGED");
        return Ok(());
    };
    // 查询结果冻结来源摘要与固定提交，不把远端分支当作确认凭据。
    let preview = check_remote(store.ok_or_else(usage)?, Some(source["id"].as_str().ok_or_else(usage)?))?;
    state["local"] = preview["package"]["resources"].clone();
    let message = if preview["available"] == true { "检测到可更新资源" } else { "资源无需更新" };
    state["log"] = json!(["INFO", "check_finished", message]);
    attach(state, preview);
    Ok(())
}

fn apply(state: &mut Value, store: Option<Store>) -> io::Result<()> {
    let mut preview = state["preview"].take();
    if preview["available"] != true {
        state["error"] = json!("请先检测资源。");
        state["errorCode"] = json!("RESOURCE_CHECK_REQUIRED");
        return Ok(());
    }
    require_installed_resources()?;
    let games = preview["games"].as_object().ok_or_else(usage)?;
    // 沿用原生进度帧，UI 无需计算清单数和实际同步的游戏包数。
    super::super::progress::desktop_games(games.len())?;
    // 每次确认消费原票据中的授权，新票据不会带回已消费的 Runtime 摘要。
    let digest = preview.as_object_mut().and_then(|fields| fields.remove("runtimeDigest"));
    // 最终发布仍会在锁内按来源摘要核验实际仓库。
    let commit = preview["commit"].as_str().ok_or_else(usage)?;
    let key = preview["origin"].as_str().ok_or_else(usage)?;
    let approval = super::super::runtime::Approval::Preview(digest.as_ref().and_then(Value::as_str));
    let result = apply_remote(store.ok_or_else(usage)?, (OsStr::new(commit), Some(key)), approval)?;
    // 对照发布后的预期状态重新核验落盘内容，不能沿用发布前的游戏摘要。
    if result["restartRequired"] == true
        && let Some(revision) = preview["runtimeRevision"].as_u64()
    {
        // 本次发布只提交了一次选择。如果其他窗口又回滚，刷新时仍将淘汰该票据。
        preview["runtimeRevision"] = json!(revision.saturating_add(1));
    }
    preview::applied(&mut preview, &result["package"])?;
    refresh(state, preview, &result)?;
    let message = if result["changed"] == true { "已发布新的资源" } else { "资源已是当前版本" };
    state["log"] = json!(["INFO", "apply_finished", message]);
    Ok(())
}

// 发布与全量恢复都从磁盘重新取版本，是否需要重新打开启动器由发布结果决定。
fn refresh(state: &mut Value, preview: Value, result: &Value) -> io::Result<()> {
    *state = snapshot(preview)?.0;
    state["changed"] = result["changed"].clone();
    state["restartRequired"] = result["restartRequired"].clone();
    Ok(())
}

// 全量恢复必须在安装模式中执行，工作树只允许读取。
fn restore_all(state: &mut Value, id: Option<&str>) -> io::Result<()> {
    require_installed_resources()?;
    let result = restore::remote(id)?;
    refresh(state, Value::Null, &result)?;
    if state["missing"] == true {
        return Err(invalid("资源目录仍未就绪。"));
    }
    state["log"] = json!(["INFO", "restore_finished", "全量拉取完成，资源已就绪"]);
    Ok(())
}

// 回送上一份私有回执，不信任页面提供的提交、来源摘要或本地版本。旧整数版本始终按原始 JSON 解析。
fn ticket(input: impl Read) -> io::Result<Value> {
    const LIMIT: u64 = 8 * 1024 * 1024;
    // 首次读取没有前一次回执，其他输入按可用最大尺寸有界读取。
    let mut bytes = Vec::new();
    input.take(LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Ok(Value::Null);
    }
    if bytes.len() as u64 > LIMIT {
        return Err(usage());
    }
    serde_json::from_slice(&bytes).map_err(|_| usage())
}

// 只有检测与全量恢复允许由窗口指定来源标识。
fn run((action, args): (&str, &[OsString]), state: &mut Value, store: Option<Store>) -> io::Result<()> {
    match action {
        "desktop-read" if args.is_empty() => Ok(()),
        "desktop-check" => check(state, store, optional_id(args)?),
        "desktop-restore" => {
            // 全量拉取由恢复入口自行取得目标锁。
            drop(store);
            restore_all(state, optional_id(args)?)
        }
        "desktop-apply" if args.is_empty() => apply(state, store),
        _ => Err(usage()),
    }
}

// 旧版整数可能超出 JS 的安全范围。与点分版本一样只给页面文本，私有确认仍保留原始类型。
fn format_versions(value: &mut Value) {
    match value {
        Value::Number(n) => *value = Value::String(n.to_string()),
        Value::Object(entries) => entries.values_mut().for_each(format_versions),
        Value::Array(items) => items.iter_mut().for_each(format_versions),
        _ => (),
    }
}

fn receipt(mut state: Value, window: bool) -> io::Result<Value> {
    let ticket = serde_json::to_string(&state["preview"])?;
    state["preview"] = preview::display(state["preview"].take(), &state["localGames"]);
    let log = state.as_object_mut().and_then(|s| s.remove("log"));
    // 预览过期是前置条件变化，无须另立一个故障诊断。
    let expected = matches!(state["errorCode"].as_str(), Some("RESOURCE_CHECK_REQUIRED" | "RESOURCE_SOURCE_CHANGED"));
    if !window {
        return Ok(json!({"value":state,"ticket":ticket,"log":log}));
    }
    format_versions(&mut state);
    Ok(json!({"value":state,"ticket":ticket,"log":log,"expected":expected}))
}

pub(super) fn reply(action: &str, args: &[OsString], mut out: impl Write) -> io::Result<()> {
    let preview = ticket(io::stdin().lock())?;
    let (mut state, store) = snapshot(preview)?;
    let result = run((action, args), &mut state, store);
    // 发布可能只完成了部分条目。失败仍以首个错误为准，同时向窗口交付最新的可核实磁盘状态。
    if result.is_err() {
        if let Ok((fresh, _)) = snapshot(Value::Null) {
            state = fresh;
        }
        state["preview"] = Value::Null;
    }
    serde_json::to_writer(&mut out, &receipt(state, crate::server::window_operation_id().is_some())?)?;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_and_ticket_keep_adjacent_versions_distinct() -> io::Result<()> {
        let preview = json!({"available":true, "remote":{"a":9007199254740992_u64}, "package":{"resources":{"a":9007199254740993_u64}}});
        let state = json!({"local":preview["package"]["resources"],"localGames":{"demo":"1.0.0"},"preview":preview});
        let reply = receipt(state.clone(), true)?;
        // 窗口版本全部可精确比较，预览的布尔值与私有确认类型保持原样。
        assert_eq!(reply["value"]["local"]["a"], "9007199254740993");
        assert_eq!(reply["value"]["preview"]["remote"]["a"], "9007199254740992");
        assert_eq!(reply["value"]["preview"]["package"]["resources"], reply["value"]["local"]);
        assert_eq!(reply["value"]["localGames"]["demo"], "1.0.0");
        assert_eq!(reply["value"]["preview"]["available"], true);
        assert_eq!(serde_json::from_str::<Value>(reply["ticket"].as_str().unwrap())?, preview);
        assert_eq!(receipt(state, false)?["value"]["preview"], preview);
        Ok(())
    }

    #[test]
    // 相邻的两个大整数在 JavaScript 中不可精确区分，过期检查必须使用原始账本。
    fn source_and_local_version_are_both_required() -> io::Result<()> {
        let preview = json!({"origin":"key","available":true,"package":{"resources":{"a":9007199254740993_u64}}});
        let mut state = json!({"sources":[{"key":"key","id":"first"}],"local":preview["package"]["resources"]});
        attach(&mut state, preview.clone());
        assert_eq!(state["selected"], "first");
        state["local"]["a"] = json!(9007199254740992_u64);
        attach(&mut state, preview.clone());
        assert!(state["selected"].is_null());
        apply(&mut state, None)?;
        assert_eq!(state["errorCode"], "RESOURCE_CHECK_REQUIRED");
        assert_eq!(receipt(state.clone(), true)?["expected"], true);
        state["local"] = preview["package"]["resources"].clone();
        state["sources"][0]["key"] = json!("changed");
        for missing in [false, true] {
            state["missing"] = json!(missing);
            attach(&mut state, preview.clone());
            assert!(state["preview"].is_null());
        }
        Ok(())
    }
}
