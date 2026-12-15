//! 主机快照不加载图形库。每个驱动探针单独执行，崩溃或超时只影响自己的字段。

use serde_json::{Value, json};
use std::{
    io::{self, Read, Seek},
    process::Command,
    thread,
    time::Duration,
};

/// 复用异位数 Vulkan 探针的匿名文件和进程组回收，避免继承的输出管道阻止退出。
pub(super) fn completed_output(command: &mut Command, timeout: Duration, limit: u64) -> io::Result<String> {
    let mut output = tempfile::tempfile()?;
    crate::stop_with_parent(command);
    let status = super::dependencies::run_command(command, output.try_clone()?.into(), timeout)?;
    // 子进程的退出状态优先于 stdout，截断输出不能当成成功快照。
    let size = output.metadata()?.len();
    if !status.success() || size > limit {
        return Ok(String::new());
    }
    output.rewind()?;
    let mut text = String::with_capacity(size as usize);
    output.take(size).read_to_string(&mut text)?;
    Ok(text)
}

/// 失败信息只描述探测阶段，日志不携带原始驱动输出。
type Reply = Result<Value, &'static str>;

fn parse_probe(key: &str, text: &str) -> Reply {
    if text.is_empty() {
        return Err("图形探测进程未返回完整结果");
    }
    // JSON 错误的正文可能来自第三方驱动，不向页面和诊断日志回显原文。
    let value: Value = serde_json::from_str(text).map_err(|_| "原生助手返回了无效 JSON")?;
    match key {
        "native" if !value["gpus"].is_array() => Err("系统探测回执缺少 GPU 列表"),
        "gl" if !value.is_null() && !value["renderer"].is_string() => Err("OpenGL 回执缺少渲染器"),
        _ => Ok(value),
    }
}

fn probe(key: &str, action: &str, seconds: u64) -> Reply {
    let mut command = Command::new("/proc/self/exe");
    // 实际命令由当前 Rust 宿主固定，不继承窗口转发地址，也不接收页面提供的程序或参数。
    command.arg(action).env_remove("SSMT4_DESKTOP_BUSINESS");
    let text = completed_output(&mut command, Duration::from_secs(seconds), 512 * 1024).map_err(|_| "图形探测进程启动失败或超时")?;
    parse_probe(key, &text)
}

fn merge(result: &mut Value, native: Reply, gl: Reply) {
    // OpenGL 返回 null 表示确实未发现渲染器，只有探测失败时才提供诊断。
    for (key, reply, error) in [("native", native, "原生系统探测失败。"), ("gl", gl, "OpenGL 探测失败。")] {
        result[key] = match reply {
            Ok(value) => value,
            Err(cause) => {
                result["probeErrors"][key] = json!({ "error": error, "cause": cause });
                Value::Null
            }
        };
    }
}

pub(super) fn graphics(result: &mut Value) {
    // OpenGL 等待显示服务器的时间与 Vulkan 枚举预算互不相加。
    let gl = thread::Builder::new().spawn(|| probe("gl", "ui-opengl", 5));
    let native = probe("native", "ui-system-info", 15);
    let receipt = gl.ok().and_then(|handle| handle.join().ok()).unwrap_or(Err("OpenGL 工作线程不可用"));
    merge(result, native, receipt);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_failures_keep_host_and_never_echo_output() {
        // 一路失败仍保留可用的 GPU 证据和主机字段。
        let mut value = json!({"memory":4096});
        merge(&mut value, parse_probe("native", "private_probe_input"), parse_probe("gl", r#"{"renderer":"fixture"}"#));
        assert_eq!(value["memory"], 4096);
        assert_eq!(value["gl"]["renderer"], "fixture");
        assert!(value["native"].is_null());
        assert_eq!(value["probeErrors"]["native"]["cause"], "原生助手返回了无效 JSON");
        assert!(!value.to_string().contains("private_probe_input"));
        assert!(parse_probe("native", "{}").unwrap_err().contains("GPU"));
        assert!(parse_probe("gl", "{}").is_err());
    }

    #[test]
    fn absent_renderer_is_not_a_probe_failure() {
        let mut value = json!({});
        merge(&mut value, parse_probe("native", r#"{"gpus":[]}"#), parse_probe("gl", "null"));
        assert_eq!(value, json!({"native":{"gpus":[]}, "gl":null}));
    }
}
