//! 与图形驱动分进程采集基础主机信息。驱动阻塞或崩溃时这些字段仍然可用。
use rustix::system::{sysinfo, uname};
use serde::Deserialize;
use serde_json::json;
use std::{env, ffi::OsString, fs, io, path::Path};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GraphicsDiagnostics {
    version: u8,
    selectors: Vec<String>,
}

fn selectors() -> io::Result<Vec<String>> {
    // 这些值可以进入界面。远端候选和活动快照始终无法扩大允许读取的集合。
    let policy: GraphicsDiagnostics = crate::server::filesystem::runtime::bundled_runtime("hostGraphicsDiagnostics")?;
    if policy.version != 1 || policy.selectors.len() > 32 || !policy.selectors.iter().all(|key| valid_selector(key)) {
        return Err(io::Error::other("随包的宿主图形诊断策略无效"));
    }
    Ok(policy.selectors)
}

fn valid_selector(key: &str) -> bool {
    !key.is_empty() && key.len() <= 96 && key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

fn cpu_model(source: &str) -> Option<&str> {
    // 保留第一颗处理器的可读名称。部分架构只提供 Processor 字段。
    let fields = source.lines().filter_map(|line| line.split_once(':'));
    for key in ["model name", "Processor", "Hardware"] {
        if let Some((_, name)) = fields.clone().find(|(name, value)| name.trim() == key && !value.trim().is_empty()) {
            return Some(name.trim());
        }
    }
    None
}

fn packaging() -> Option<&'static str> {
    if Path::new("/.flatpak-info").exists() {
        return Some("Flatpak");
    }
    env::var_os("SNAP").filter(|v| !v.is_empty()).map(|_| "Snap")
}

// 当前用户可能同时指定多项选择规则，按显示顺序逐项保留。
// 值需要以单行文本显示；终端控制字符和超长值不会进入界面。
fn selector(key: &str) -> Option<String> {
    env::var(key).ok().filter(|v| !v.is_empty() && v.len() <= 512 && !v.chars().any(char::is_control)).map(|value| format!("{key}={value}"))
}

pub fn ui_host_info(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let desktop = args == [std::ffi::OsStr::new("desktop")];
    if !desktop && !args.is_empty() {
        return Err(io::Error::other("ui-host-info 参数无效"));
    }
    let cpu = fs::read_to_string("/proc/cpuinfo").unwrap_or_default();
    let system = uname();
    let stats = sysinfo();
    // 内核提供的内存以 mem_unit 为单位，接口一直使用字节。
    let memory = u64::from(stats.mem_unit) * stats.totalram;
    let selection: Vec<_> = selectors()?.iter().filter_map(|key| selector(key)).collect();
    let mut value = json!({"cpu":cpu_model(&cpu),"arch":system.machine().to_string_lossy(),"kernel":system.release().to_string_lossy(),
        "memory":memory,"selection":selection,"packaging":packaging()});
    // 单独查询主机时不启动图形驱动，桌面一次取得独立的图形探测回执。
    if desktop {
        super::window::graphics(&mut value);
    }
    Ok(serde_json::to_writer(out, &value)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    #[test]
    fn labels_are_taken_from_the_first_readable_model() {
        assert_eq!(cpu_model("processor : 0\nmodel name : CPU 1\nmodel name : CPU 2\n"), Some("CPU 1"));
        assert_eq!(cpu_model("Processor : ARMv7\n"), Some("ARMv7"));
        // 内核没提供可读名称时，不要将逻辑核序号用作型号。
        assert_eq!(cpu_model("processor : 0\n"), None);
    }

    #[test]
    fn host_snapshot_contains_memory_in_bytes_and_no_unrelated_environment() -> io::Result<()> {
        let mut output = Vec::new();
        ui_host_info(&[], &mut output)?;
        let value: Value = serde_json::from_slice(&output)?;
        assert!(value["arch"].is_string());
        assert!(value["kernel"].is_string());
        assert!(value["memory"].as_u64().unwrap() > 1024 * 1024);
        // 选择策略只接受允许的设备覆盖键；禁止从命令行传入新的环境变量名。
        let permitted = selectors()?;
        for pair in value["selection"].as_array().unwrap() {
            let (name, _) = pair.as_str().unwrap().split_once('=').unwrap();
            assert!(permitted.iter().any(|key| key == name));
        }
        assert!(ui_host_info(&["HOME".into()], io::sink()).is_err());
        Ok(())
    }
}
