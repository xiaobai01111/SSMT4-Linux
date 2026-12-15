//! Windows 兼容层的应用级设置。依据登记入口和运行协议生成，所有游戏走同一条路径。
use super::{RuntimeMode, environment, options::MigotoMode, tools::path};
use serde_json::{Value, json};
mod session_env;
pub(super) use session_env::{dx12_environment, inherited_bridge_environment};
use std::{io, path::Path};

// 安装在 Prefix 中的入口已经是受管主程序，无需再套一层发行方启动器。
pub(super) fn sidecar(target: &Value, files: &Value) -> bool {
    files["entryInPrefix"] != true && !target["prefixLauncher"].is_null()
}

// Wine 使用实际游戏的文件名作为 AppDefaults 键。中间的启动器或 Bridge 不能代替它。
fn application<'a>(input: &'a Value, files: &'a Value) -> io::Result<&'a str> {
    let target = &input["target"];
    let entry = if sidecar(target, files) { &target["entry"] } else { &files["executable"] };
    let body = input["migoto"].get("publisherBody").filter(|v| v.is_string()).unwrap_or(entry);
    path(body).file_name().and_then(|part| part.to_str()).ok_or_else(|| io::Error::other("游戏主程序文件名无效。"))
}

// 导入和版本设置与实际进程使用相同的 Proton；暂存后的工具路径由宿主绑定。
pub(super) fn registry(input: &Value, result: &Value) -> io::Result<Value> {
    let settings = &result["proton"];
    let mut commands = Vec::new();
    let reg = r"C:\windows\system32\reg.exe";
    if let Some(file) = settings["registry"].as_str() {
        commands.push(json!([reg, "import", windows_path(Path::new(file))]));
    }
    // 先导入用户文件，最后写入当前应用明确选中的 Windows 版本。
    let key = format!(r"HKCU\Software\Wine\AppDefaults\{}", application(input, &result["files"])?);
    let version = settings["windows"].as_str().ok_or_else(|| io::Error::other("请选择有效的 Windows 版本。"))?;
    commands.push(json!([reg, "add", key, "/v", "Version", "/t", "REG_SZ", "/d", format!("win{version}"), "/f"]));
    Ok(Value::Array(commands))
}

// 只接受已登记的协议。旧部署可能没有能力列表，后续仍须核验部署凭据。
pub(super) fn backend(input: &Value) -> io::Result<MigotoMode> {
    let value = input["mode"].as_str().ok_or_else(|| io::Error::other("游戏配置缺少加载器标识。"))?;
    let mode = MigotoMode::try_from(value.to_owned()).map_err(io::Error::other)?;
    super::bridge::validate_protocol(mode)?;
    if let Some(list) = input.get("capabilities") {
        let allowed = list.as_array().into_iter().flatten().any(|item| item["mode"] == input["mode"]);
        if !allowed {
            return Err(io::Error::other("此游戏未登记所选 3DMigoto 后端。"));
        }
    }
    // 预检会逐项检查依赖。启动需要同时满足兼容层与所选图形协议。
    if let Some(runtime) = input.get("runtime") {
        require_runtime(mode, runtime)?;
    }
    Ok(mode)
}

// 独立查询只返回图形接口，调用方不能把它当作工作区路径。
pub(super) fn graphics_api(input: &Value) -> io::Result<Value> {
    Ok(json!(backend(input)?.definition().graphics_api))
}

fn require_runtime(mode: MigotoMode, runtime: &Value) -> io::Result<()> {
    if environment::mode(runtime)?.protocol() != RuntimeMode::Proton {
        return Err(io::Error::other("3DMigoto 需要 Proton；请切回 Proton 或关闭模组后再启动。"));
    }
    super::bridge::requirements(mode, runtime)
}

pub(super) fn windows_path(file: &Path) -> String {
    format!("Z:{}", file.to_string_lossy().replace('/', "\\"))
}
