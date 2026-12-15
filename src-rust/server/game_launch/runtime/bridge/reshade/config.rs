//! 只生成本次会话的工具配置。路径来自已验证的部署，用户选项不能指定任意节名。
use super::*;
use base64::prelude::*;
use migoto::tool_settings;

pub(super) fn managed(input: &Value) -> io::Result<Value> {
    let options = &input["settings"];
    let checked = settings(options)?;
    // 基准目录由本次会话提供。工具偏好不能改变挂载根，也不能指定预设写回路径。
    let base = windows_path(path(&input["base"]));
    let entry = format!("[INSTALL]\nBasePath={base}\n");
    let content = tool_settings::content(Protocol::Addon, options, (None, windows_path))?;
    Ok(json!({"entry":entry,"content":content,"preset":checked.copy}))
}

fn overtone(input: &Value) -> io::Result<Value> {
    let library = path(&input["library"]);
    if library.canonicalize()? != library {
        return Err(error("Overtone Mod 库不能包含链接。"));
    }
    // 节名只使用资源快照中的标识，不从本体名或任务显示名推导。
    let id = input["pin"]["game"].as_str().unwrap_or_default();
    if id.is_empty() || !id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-')) || dos_invalid(library) {
        return Err(error("未登记有效的 Overtone 运行库。"));
    }
    let folder = windows_path(library);
    // 游戏标识和库的节不能由用户偏好生成。仅可编辑的配置项读取工具映射。
    let locale = tool_settings::content(Protocol::Native, &input["settings"], (input["language"].as_str(), windows_path))?;
    Ok(json!(format!("{locale}[Game.{id}]\r\nLibrary={folder}\r\n[Runtime.{id}]\r\nLink=0\r\n")))
}

fn seed(input: &Value) -> io::Result<Value> {
    let invalid = || error("WWMI-DX12 原版插件包不完整或与登记的 SHA-256 不符。");
    let original = input["seed"].as_str().filter(|s| s.starts_with('\u{feff}')).ok_or_else(invalid)?;
    let key = &addon_mode(input)?.definition().addon()?.workspace_key;
    let workspace = windows_path(path(&input["workspace"]));
    // 逐行处理，保留 UTF-16LE BOM、注释和原换行符。只接受一个空的目录占位项。
    let mut content = String::new();
    let mut filled = false;
    for line in original.split_inclusive('\n') {
        if !filled && placeholder(line, key) {
            content.push_str(&format!("{key} = {workspace}"));
            content.push_str(&line[line.trim_end_matches(['\r', '\n']).len()..]);
            filled = true;
        } else {
            content.push_str(line);
        }
    }
    if !filled {
        return Err(invalid());
    }
    Ok(json!(content))
}

// 不覆盖已有 WWMI 路径或包含其他表达式的赋值。
fn placeholder(line: &str, key: &str) -> bool {
    line.split_once('=').is_some_and(|(name, value)| name.trim_end() == key && value.trim().is_empty())
}

fn addon(input: &Value) -> io::Result<Value> {
    let host = &input["host"];
    let base = path(&host["base"]);
    // 配置可能在检测后被修改，重新读取同一份字节并确认插件目录仍与原计划匹配。
    let config = &addon_mode(input)?.definition().addon()?.host_config;
    let source = manual::Config::read_from(&base.join(config))?;
    if source.setting("addon.addonpath") != host["addonSetting"].as_str() {
        return Err(error("ReShade 插件目录在准备期间已改变，请重新检测。"));
    }
    // 插件搜索路径只指向合并视图，保留原件供挂载时字节比对。
    let dir = windows_path(&path(&input["root"]).join("addon-view"));
    let content = source.with_directory(&dir);
    let original = BASE64_STANDARD.encode(&source.bytes);
    let updated = BASE64_STANDARD.encode(content);
    Ok(json!({"path":base.join(config),"original":original,"updated":updated}))
}

// 配置转换在只读通道内完成，返回结果仅供私有目录暂存。
pub(super) fn materialize(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "addon-ini" => addon(input),
        "overtone-ini" => overtone(input),
        "wwmi-ini" => seed(input),
        _ => Err(error("游戏执行器请求无效。")),
    }
}
