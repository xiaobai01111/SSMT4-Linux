//! 将跨进程共用的规则嵌入宿主，发布包不必提供可修改的 Rust 运行时规则文件。

use serde::Deserialize;
use std::{
    fs::{self, File},
    io::{self, Write},
    path::Path,
};

const SOURCE: &str = "src/shared/limits.toml";

// 四个整数字段必须齐全；拼错名字不能用零补齐，否则旧配置会读出错误默认值。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rules<'a> {
    ranges: Ranges,
    #[serde(borrow)]
    global_bytes_per_second: Bandwidth<'a>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ranges {
    active_tasks: Range,
    connections: Range,
    per_file: Range,
    network_timeout_seconds: Range,
}

// 与调度器的存储宽度一致：超出 u16 的规则不能进入生成的模块。
#[derive(Deserialize)]
struct Range {
    min: u16,
    max: u16,
    default: u16,
}

// 带宽跨 IPC 使用十进制字符串，避免 JavaScript 在 u64 上界丢失精度。
#[derive(Deserialize)]
struct Bandwidth<'a> {
    max: &'a str,
    default: &'a str,
}

pub(super) fn emit(out: &Path) -> io::Result<()> {
    // TOML 不在 Rust 源码目录，单独修改它也必须让 Cargo 更新二进制中的限制。
    println!("cargo:rerun-if-changed={SOURCE}");
    let source = fs::read_to_string(SOURCE)?;
    let Rules { ranges, global_bytes_per_second } = toml::from_str(&source).map_err(io::Error::other)?;
    // 只输出解析后的整数，不把 TOML 字符串当成 Rust 源码。
    let max: u64 = global_bytes_per_second.max.parse().map_err(io::Error::other)?;
    let default: u64 = global_bytes_per_second.default.parse().map_err(io::Error::other)?;
    let mut output = File::create(out.join("download_limits.rs"))?;
    // 名称对应 limits 模块里的编译期引用，与配置助手的命令行顺序无关。
    for (name, Range { min, max, default }) in [
        ("ACTIVE_TASKS_RANGE", ranges.active_tasks),
        ("CONNECTIONS_RANGE", ranges.connections),
        ("PER_FILE_RANGE", ranges.per_file),
        ("NETWORK_TIMEOUT_RANGE", ranges.network_timeout_seconds),
    ] {
        writeln!(output, "const {name}: Range = Range {{ min: {min}, max: {max}, default: {default} }};")?;
    }
    writeln!(output, "const MAX_BANDWIDTH: u64 = {max};\nconst DEFAULT_BANDWIDTH: u64 = {default};")
}
