//! 读取任务内的模板，生成只读的会话内容及受限文件变更计划。预检不会发布这些操作。
mod document;
mod optimize;
mod publish;

use super::{MigotoMode, invalid, runtime_files};
use crate::server::migoto::Protocol;
use base64::prelude::*;
use document::Settings;
use serde_json::{Value, json};
use std::{fs, io, path::Path};

fn flag(options: &Value, key: &str) -> String {
    u8::from(options[key] == true).to_string()
}

// 延时必须能被 Windows 侧的有符号毫秒字段完整表示。
fn system_options(options: &Value, resolution: &Value) -> io::Result<Vec<(&'static str, String)>> {
    let delay = options["delay"].as_u64().filter(|n| *n <= i32::MAX as u64).ok_or_else(|| invalid("3DMigoto 启动延迟无效。"))?;
    let mut system = vec![("dll_initialization_delay", delay.to_string())];
    let dimension = |key: &str| resolution[key].as_u64().filter(|n| (1..=9_007_199_254_740_991).contains(n));
    // 任一维度未知时完整保留上游值。
    if let (Some(width), Some(height)) = (dimension("width"), dimension("height")) {
        system.extend([("screen_width", width.to_string()), ("screen_height", height.to_string())]);
    }
    Ok(system)
}

// 仅从允许调整的字段生成修改项，不解释包内提供的任意编辑指令。
fn dx11_settings(options: &Value, target: &str, resolution: &Value) -> io::Result<Settings> {
    let system = system_options(options, resolution)?;
    let marking = if options["exportShaders"] == true { "clipboard hlsl asm regex" } else { "clipboard" };
    let hunting = if options["hunting"] == true { "2" } else { "0" };
    // 界面为静默开关，文件存的是是否显示警告。
    let warnings = u8::from(options["silentWarnings"] != true).to_string();
    let mut settings = vec![
        ("Logging", vec![("calls", flag(options, "callLogging")), ("debug", flag(options, "debugLogging")), ("show_warnings", warnings)]),
        ("Hunting", vec![("marking_actions", marking.into()), ("hunting", hunting.into())]),
    ];
    if options["forceRendering"] == true {
        settings.push(("Rendering", vec![("texture_hash", "1".into()), ("track_texture_updates", "1".into())]));
    }
    let bridge = &super::artifacts::storage()?.direct_bridge;
    settings.push(("Loader", vec![("target", target.to_owned()), ("loader", bridge.clone())]));
    settings.push(("System", system));
    Ok(settings)
}

fn target(value: &Value) -> io::Result<&str> {
    let app = Path::new(value.as_str().unwrap_or_default());
    let name = app.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    // 生成一行 Loader 设置，拒绝无法由 Wine 表示或能注入换行的入口。
    if !app.is_absolute() || !name.to_ascii_lowercase().ends_with(".exe") || name.contains(['\0', '\r', '\n', '\\']) {
        return Err(invalid("3DMigoto 需要已登记的有效游戏程序。"));
    }
    Ok(name)
}

fn plan(input: &Value) -> io::Result<(Vec<u8>, Vec<Value>)> {
    let mode = runtime_files::query_mode(input, Protocol::Importer)?;
    let paths = runtime_files::layout(input, mode.workspace())?;
    let settings = dx11_settings(&input["options"], target(&input["executable"])?, &input["resolution"])?;
    let template = runtime_files::path(&paths["ini"]);
    let text = optimize::template(template)?;
    if text.text.is_empty() {
        return Err(invalid(format!("加载器资源 {} 缺少非空的导入配置：{}。", mode.folder(), template.display())));
    }
    let (content, patterns) = document::render(&text.text, settings);
    // 旧快照缺少授权时，连工作区都不遍历。
    let mut edits = Vec::new();
    if input["optimizeDx11Ini"] == true {
        optimize::collect(&paths, &patterns, &mut edits)?;
    }
    Ok((text.encoded(&content), edits))
}

// 只读查询仅返回计划，不能提交修改或指定写入路径。
pub(crate) fn dx11(input: &Value) -> io::Result<Value> {
    let (bytes, edits) = plan(input)?;
    let content = BASE64_STANDARD.encode(bytes);
    Ok(json!({"content":content,"edits":edits}))
}

// 只接受宿主持有的内存快照。IPC 返回的编辑列表没有回传或执行入口。
pub(crate) fn prepare(snapshot: &Value, (executable, resolution): (&Value, &Value)) -> io::Result<Vec<u8>> {
    let mut input = snapshot.clone();
    input["executable"] = executable.clone();
    input["resolution"] = resolution.clone();
    let (bytes, edits) = plan(&input)?;
    for edit in edits {
        publish::apply(&edit)?;
    }
    Ok(bytes)
}

fn adapter(source: &str, name: &str) -> io::Result<String> {
    // 受保护配置名可由资源重命名，格式中的 Loader 段仍是必需的。
    let missing = || invalid("已登记的适配器配置缺少有效的 Loader 段。");
    let mut lines = source.split_inclusive('\n');
    let mut result = String::new();
    // 整段替换 Loader，不能保留适配包中的其他启动指令。
    let header = lines
        .by_ref()
        .find(|line| {
            result.push_str(line);
            matches!(*line, "[Loader]\n" | "[Loader]\r\n")
        })
        .ok_or_else(missing)?;
    let newline = if header.ends_with("\r\n") { "\r\n" } else { "\n" };
    let next = lines.by_ref().find(|s| s.starts_with('[')).ok_or_else(missing)?;
    result.push_str(&format!("target = {name}{newline}{newline}{next}"));
    result.extend(lines);
    Ok(result)
}

fn proxy_config(input: &Value, name: &str) -> io::Result<String> {
    let mode: MigotoMode = if let Some(loader) = input.get("loader") {
        serde_json::from_value(loader.clone())?
    } else {
        MigotoMode::for_protocol(Protocol::Proxy)?
    };
    let mods = &mode.definition().proxy()?.mods;
    Ok(format!(
        "[Loader]\ntarget = {name}\n\n[Include]\ninclude_recursive = {mods}\nexclude_recursive = DISABLED*\n\n[Hunting]\nhunting = 0\n"
    ))
}

pub(crate) fn dx12(input: &Value) -> io::Result<Value> {
    let name = target(&input["entry"])?;
    // 两种模板协议可共享表单，受管配置不能改变既有快照的协议。
    let (protocol, source) = match input.get("adapter") {
        Some(pin) => {
            // 只使用刚刚完成摘要检查的模板，不重新按路径读取。
            let mut archive = pin.clone();
            if let Some(mode) = input.get("loader") {
                archive["mode"] = mode.clone();
            }
            let checked = runtime_files::query("adapter", &archive)?;
            (Protocol::Adapter, adapter(checked["ini"].as_str().unwrap_or_default(), name)?)
        }
        None => (Protocol::Proxy, proxy_config(input, name)?),
    };
    let settings = super::tool_settings::overrides(protocol, &input["settings"])?;
    let (content, _) = document::render(&source, settings);
    Ok(json!(content))
}
