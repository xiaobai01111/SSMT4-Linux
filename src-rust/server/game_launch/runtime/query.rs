//! 工作进程的标准流查询。只接收固定的参数查询和依赖探测，不接受外部命令或写入请求。
use super::{RuntimeMode, bridge, config, entry, environment, execution, graphics, plan, tools, windows};
use crate::server::{game_launch::arguments::Arguments, migoto};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    io::{self, BufRead, Write},
    path::Path,
};

fn invalid() -> io::Error {
    io::Error::other("游戏执行器请求无效。")
}

pub(super) fn resolve(input: &Value) -> io::Result<entry::Files> {
    let profile = &input["profile"];
    let launch = config::read(profile)?;
    // 前置脚本可能修改了入口。复查时沿用同一个已锁定的前缀。
    let locked = input["lockedPrefix"].as_str().map(Path::new);
    entry::resolve(&input["target"], &launch, (RuntimeMode::from_profile(profile), locked))
}

// 只接收字符串键值，环境值类型错误时不回显原文。
fn inherited(input: &Value) -> io::Result<std::collections::BTreeMap<String, String>> {
    serde_json::from_value(input["inherited"].clone()).map_err(|_| invalid())
}

fn query(input: Value) -> io::Result<Value> {
    // 嵌套执行器也使用与宿主一致的计划，不能独立解释启动配置。
    let op = input["op"].as_str().ok_or_else(invalid)?;
    environment::scoped(input["environmentModule"].as_str(), || runtime_operation(op, &input))
}

fn runtime_operation(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "prepare" => plan::build(input, inherited(input)?, input["execute"] == true),
        "environment" => environment_query(input),
        "profile" => {
            let profile = &input["profile"];
            config::normalize(profile, &config::read(profile)?)
        }
        _ => graphics_operation(op, input),
    }
}

// 图形能力与桥接器环境都按本次显式声明查询。
fn graphics_operation(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "backend" => windows::graphics_api(input),
        "dx12" => bridge_environment(input),
        _ => session(op, input),
    }
}

fn bridge_environment(input: &Value) -> io::Result<Value> {
    use migoto::{MigotoMode, Protocol};
    let mode = if let Some(selected) = input.get("mode") {
        serde_json::from_value(selected.clone())?
    } else {
        let paths = &input["paths"];
        let protocol = if paths["original"].is_object() {
            Protocol::Addon
        } else if paths["overtone"].is_object() {
            Protocol::Native
        } else {
            Protocol::Proxy
        };
        MigotoMode::for_protocol(protocol)?
    };
    windows::dx12_environment(input, mode)
}

// 兼容单独运行的执行器，桌面动作直接调用同一实现。
fn session(op: &str, input: &Value) -> io::Result<Value> {
    // 所有执行阶段的回执仅使用同一个专用协议，不让未知动作落到组件查询。
    if op.starts_with("execution-") {
        return execution::inspect(op, input);
    }
    match op {
        // 公开路径回执排除内部的登记类型和前缀路由信息。
        "paths" => Ok(super::public_paths(resolve(input)?)),
        "preview" => plan::preview(&plan::build(input, inherited(input)?, false)?),
        "migoto-check" => bridge::report(input),
        "dx12-verify" => bridge::verify(input),
        _ => preflight(op, input),
    }
}

// 环境查询只对传入的快照操作，绝不隐式导出宿主的进程环境。
fn environment_query(input: &Value) -> io::Result<Value> {
    let profile = &input["profile"];
    let config = config::normalize(profile, &config::read(profile)?)?;
    let scope = environment::Scope::selected(input, bridge::select(input, &config)?);
    environment::build((&config, &input["target"]), (&input["files"], scope), inherited(input)?)
}

// 预检要逐项报告失败，例如组件缺失时仍可以校验游戏入口和附加参数。
fn preflight(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "files" => Ok(serde_json::to_value(resolve(input)?)?),
        "arguments" => Ok(json!(Arguments::tokenize(input["source"].as_str().ok_or_else(invalid)?)?)),
        "renderer" => Ok(json!(plan::renderer(
            serde_json::from_value(input["args"].clone()).map_err(|_| invalid())?,
            input["extra"].as_str().unwrap_or_default(),
            input["flag"].as_str().unwrap_or_default()
        )?)),
        "proton" => Ok(json!(tools::proton_path(&input["settings"], input.get("versions"))?)),
        "graphics" => tools::graphics(&input["runtime"], input["kind"].as_str().ok_or_else(invalid)?),
        _ => component(op, input),
    }
}

// 只读预检与真实会话共享二进制格式和架构检查。
fn component(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "dx11-check" => migoto::dx11::check(input),
        "migoto-files" => migoto::runtime_files::query(input["kind"].as_str().ok_or_else(invalid)?, input),
        "graphics-check" => graphics::verify(input),
        "pe64" => Ok(json!(graphics::pe64(tools::path(&input["path"]))?)),
        _ => bridge::mounting(op, input),
    }
}

// 每个进程只处理一个请求。使用换行分帧，调用方无须先关闭标准输入。
pub fn runtime_query(args: &[OsString], reader: impl BufRead, out: impl Write) -> io::Result<()> {
    if !args.is_empty() {
        return Err(invalid());
    }
    // 与现有私有协议一样，错误内容不能包含传入的原始配置或环境值。
    const LIMIT: u64 = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    // 多读一个字节区分恰好达到上限的请求和被截断的请求。
    reader.take(LIMIT + 1).read_until(b'\n', &mut bytes)?;
    let result =
        if bytes.len() as u64 > LIMIT { Err(invalid()) } else { serde_json::from_slice(&bytes).map_err(|_| invalid()).and_then(query) };
    let response = match result {
        Ok(value) => json!({"value":value}),
        Err(error) => json!({"error":error.to_string()}),
    };
    serde_json::to_writer(out, &response)?;
    Ok(())
}
