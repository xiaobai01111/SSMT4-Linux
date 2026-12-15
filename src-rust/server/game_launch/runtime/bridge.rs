//! Linux 宿主冻结本次 Bridge 会话，预览与启动使用完全相同的 argv。
mod check;
use crate::server::migoto::BridgeStrategy;
#[cfg(test)]
use crate::server::migoto::Protocol;
pub(super) use check::{report, verify};
mod contract;
pub(super) use contract::{requirements, validate_protocol};
mod direct;
mod dx12;
mod mount;
mod staging;
pub(super) use staging::mounted;
#[cfg(debug_assertions)]
pub(super) use staging::staging_fixture;
mod probe;
mod reshade;
mod session;
pub(super) use session::run;
#[cfg(test)]
mod tests;

use super::{
    entry, plan,
    tools::{self, path},
    windows::{self, windows_path},
};
use crate::server::migoto::{self, MigotoMode, runtime_files};
use rustix::fs::Access;
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};
use uuid::Uuid;

// 只有使用挂载视图的会话需要额外检查图形设备。普通启动不依赖加载器。
pub(super) fn verify_launch(input: &Value) -> io::Result<()> {
    let plan = &input["plan"];
    if !plan["bridge"].is_object() {
        return Ok(());
    }
    if plan["dx12"].is_object() && input["migoto"]["vulkan64"] != "available" {
        return Err(error(check::VULKAN));
    }
    let selected = serde_json::from_value(plan["bridge"]["config"]["loader"]["id"].clone())?;
    check::active(&plan["files"], selected)
}

fn error(message: &str) -> io::Error {
    io::Error::other(message.to_owned())
}

// Wine 不能表示的路径在生成命令前直接拒绝。
fn dos_invalid(file: &Path) -> bool {
    file.to_string_lossy().chars().any(|c| c.is_control() || r#"\:<>"|?*"#.contains(c))
}

fn exe(file: &Path) -> bool {
    file.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

// 渲染模式是协议名。具体参数、工具版本和授权均来自当前任务的资源快照。
pub(super) fn select(input: &Value, config: &Value) -> io::Result<Option<MigotoMode>> {
    let snapshot = &input["migoto"];
    if snapshot.is_null() || config["launch"]["migotoEnabled"] != true {
        return Ok(None);
    }
    let mode = &config["launch"]["migotoMode"];
    // 旧资源允许没有能力清单，存在清单时必须命中所选模式。
    let mut request = json!({"mode":mode,"runtime":config["runtime"]});
    if let Some(list) = snapshot.get("capabilities") {
        request["capabilities"] = list.clone();
    }
    let selected = windows::backend(&request)?;
    // 先排除无法传参的发行方通道，避免将启动器误报成缺失的游戏本体。
    if selected.bridge_strategy()? == BridgeStrategy::Mounted {
        dx12::route(&input["target"])?;
    }
    // 保留下载或部署凭据的原始错误，防止无声切换到普通启动。
    if let Some(detail) = snapshot["deploymentError"].as_str() {
        return Err(error(detail));
    }
    Ok(Some(selected))
}

pub(super) fn attach(result: &mut Value, input: &Value, (mode, args): (MigotoMode, Vec<String>)) -> io::Result<()> {
    let strategy = mode.bridge_strategy()?;
    let target = &input["target"];
    let snapshot = &input["migoto"];
    let files = &result["files"];
    if strategy == BridgeStrategy::Direct {
        result["bridge"] = direct::build(snapshot, (target, files), (mode, args))?;
    } else {
        let (bridge, mut dx12) = dx12::build(snapshot, (target, files), (mode, args))?;
        if let Some(original) = dx12.get_mut("original") {
            reshade::bind(original, (result, target), (&snapshot[&mode.definition().argument_field], mode))?;
        }
        // 环境和命令来自同一份路径快照，最终游戏之外的进程不继承这些设置。
        result["gameEnv"] = dx12::overrides(result, (&bridge, &dx12), mode)?;
        result["bridge"] = bridge;
        result["dx12"] = dx12;
    }
    contract::complete(result, input, mode)
}

// 只有外部导入且已解析到不同的可执行文件时，界面才提供恢复登记入口的操作。
fn conflict(target: &Value, files: &Value) -> Option<Value> {
    if target["imported"] != true || super::mod_bridge::is_publisher_route(target) {
        return None;
    }
    let root = path(&target["gameDir"]).canonicalize().ok()?;
    // 通过真实路径识别指向同一程序的自定义别名。
    let registered = root.join(path(&target["entry"])).canonicalize().ok()?;
    let custom = path(&files["executable"]);
    (registered.starts_with(root) && registered != custom && exe(&registered)).then(|| json!({"registered":registered,"custom":custom}))
}

fn target_check(input: &Value) -> io::Result<Value> {
    let target = &input["target"];
    let files = &input["files"];
    let mode: MigotoMode = serde_json::from_value(input["mode"].clone())?;
    // 按草稿所选模式检查；即使开关关闭也可单独核验登记入口。
    let args = &input["args"];
    let result = if mode.bridge_strategy()? == BridgeStrategy::Direct {
        direct::build(&input["snapshot"], (target, files), (mode, serde_json::from_value(args.clone())?)).map(|_| Value::Null)
    } else {
        dx12::entry_info(target, files, mode)
    };
    // 预检保留逐项错误，不将入口冲突包装成进程通信失败。
    match result {
        Err(reason) if let Some(pair) = conflict(target, files) => Ok(json!({"error":reason.to_string(),"entryConflict":pair})),
        other => other,
    }
}

// 渲染器不能指定要探测的工具、脚本、待执行命令或写入路径。
pub(super) fn mounting(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "dx12-probe" => probe::mount(input["overtone"] == true).map(|()| Value::Null),
        _ => inspect(op, input),
    }
}

// 文件查询不执行命令、写入配置或创建命名空间。
pub(super) fn inspect(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "bridge-target" => target_check(input),
        "dx11-ini" => migoto::ini::dx11(input),
        "dx12-ini" => migoto::ini::dx12(input),
        "dx11-session" => direct::session(input),
        "selection" => runtime_files::selected(input["part"].as_str().unwrap_or_default(), &input["snapshot"]),
        _ => bindings(op, input),
    }
}

// 各协议的文件校验错误保留在原始项目中，不合并为笼统的环境错误。
fn bindings(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "dx12-route" => dx12::route(&input["target"]).map(|_| Value::Null),
        "dx11-bind" => mount::compiler(input),
        "dx12-assets" => mount::assets(input),
        _ => reshade::inspect(op, input),
    }
}
