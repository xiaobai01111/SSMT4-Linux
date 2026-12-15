//! 按活动快照选择会话所需的部署项。单项预检与实际启动使用同样的版本和摘要约束。
use super::*;
use crate::server::migoto::Protocol;
use crate::server::{
    game_install::manifest::hex,
    migoto::sources::{stable_tag, stable_version},
};

// 快照字段的类型必须严格匹配，数组或数字不参与字符串比较。
fn string(value: &Value) -> &str {
    value.as_str().unwrap_or_default()
}

// 与下载和部署共用小写十六进制摘要约束。
fn hashes(pin: &Value, keys: &[&str]) -> bool {
    keys.iter().all(|key| hex(string(&pin[key]), 64))
}

// 只接收宿主解析过的部署位置，拒绝 C 字符串截断。
fn absolute(value: &Value) -> bool {
    path(value).is_absolute() && !string(value).contains('\0')
}

// 单 DLL 模式不能将原版插件包解释为 ProjectBunny。
fn bunny(snapshot: &Value) -> io::Result<Value> {
    let pin = &snapshot["dx12"];
    let valid = super::super::registry::package(string(&pin["importer"]), Protocol::Proxy)
        && stable_tag(string(&pin["version"]), 'v')
        && hashes(pin, &["sha256"])
        && super::super::valid_renderer_argument(string(&pin["argument"]));
    if !snapshot["wwmiDx12"].is_null() || !valid {
        return Err(invalid("此游戏没有已验证登记的 DX12 3DMigoto 后端。"));
    }
    Ok(pin.clone())
}

// 预检先判断协议是否登记，随后再报告文件是否可用。
fn library(snapshot: &Value) -> io::Result<Value> {
    let pin = bunny(snapshot)?;
    let source = &snapshot["dx12Library"];
    if !absolute(source) {
        return Err(invalid(NO_LIBRARY));
    }
    Ok(json!({"source":source,"sha256":pin["sha256"]}))
}

fn config(snapshot: &Value) -> io::Result<Value> {
    let pin = &snapshot["dx12"]["adapter"];
    // 适配器使用大写 V 的发行标签，不能复用主 DLL 的下载收据。
    if !super::super::registry::package(string(&pin["id"]), Protocol::Adapter)
        || !stable_tag(string(&pin["version"]), 'V')
        || !hashes(pin, &["sha256"])
    {
        return Err(invalid("此游戏没有已验证登记的 ZZMIDX12 配置。"));
    }
    let source = &snapshot["adapterIni"];
    if !absolute(source) || !path(source).ends_with(artifacts::adapter_config()?) {
        return Err(invalid("请部署已登记版本的 ZZMIDX12 配置包。"));
    }
    Ok(json!({"source":source,"sha256":pin["sha256"]}))
}

// 原版与原生库允许同时登记，不能混用另一条渲染路径。
fn registered(snapshot: &Value) -> bool {
    !string(&snapshot["importer"]).is_empty() && snapshot["dx12"].is_null()
}

fn original(snapshot: &Value) -> io::Result<Value> {
    let pin = &snapshot["wwmiDx12"];
    if !registered(snapshot)
        || !super::super::registry::package(string(&pin["package"]), Protocol::Addon)
        || !hashes(pin, &["sha256", "runtimeSha256"])
    {
        return Err(invalid("此游戏未登记原版 WWMI-DX12 资源包。"));
    }
    Ok(pin.clone())
}

// 包的指纹和整个下载归档的哈希分开保存。
fn package(snapshot: &Value) -> io::Result<Value> {
    let pin = original(snapshot)?;
    let root = &snapshot["wwmiDx12Files"];
    if !absolute(root) {
        return Err(invalid("请在「ReShade 管理」中下载并部署原版 WWMI-DX12。"));
    }
    Ok(json!({"root":root,"runtimeSha256":pin["runtimeSha256"]}))
}

fn reshade(snapshot: &Value) -> io::Result<Value> {
    // 老清单不接管手动安装，已声明的托管版本则不能静默回退。
    let Some(pin) = snapshot["wwmiDx12"].get("reshade") else { return Ok(Value::Null) };
    let version = string(&pin["version"]);
    // 文件长度会经 JSON 传入工作器，必须能精确表示。
    let valid_size = pin["size"].as_u64().is_some_and(|n| (1..=9_007_199_254_740_991).contains(&n));
    if !stable_version(version) || !valid_size || !hashes(pin, &["sha256", "runtimeSha256"]) {
        return Err(invalid("已登记的 ReShade 完整插件版版本或摘要无效。"));
    }
    let file = &snapshot["reshadeLibrary"];
    if !absolute(file) {
        return Err(invalid(format!("请在「ReShade 管理」中下载并部署已登记的 ReShade {version} 完整插件版。")));
    }
    Ok(json!({"path":file,"version":version,"runtimeSha256":pin["runtimeSha256"],"settings":snapshot["toolSettings"]}))
}

fn overtone_pin(snapshot: &Value) -> io::Result<Value> {
    let pin = &snapshot["overtone"];
    // 与资源导入器共享节名、目录名及渲染开关的校验。
    let valid = overtone::valid_binding(string(&pin["game"]), string(&pin["library"]), string(&pin["argument"]));
    if !registered(snapshot)
        || !valid
        || !stable_version(string(&pin["version"]))
        || !hashes(pin, &["dxgiSha256", "d3d12Sha256", "startSha256"])
    {
        return Err(invalid("未登记有效的 Overtone 运行库。"));
    }
    // 可选编译器是独立发行物，不能使用原版三件套中的文件替代。
    if let Some(c) = pin.get("compiler")
        && !(stable_tag(string(&c["version"]), 'v') && hashes(c, &["sha256"]))
    {
        return Err(invalid("Overtone 着色器编译器登记无效。"));
    }
    Ok(pin.clone())
}

fn native(snapshot: &Value, mode: MigotoMode) -> io::Result<Value> {
    let pin = overtone_pin(snapshot)?;
    let root = &snapshot["overtoneFiles"];
    if !absolute(root) {
        return Err(invalid("请先在「Overtone 管理」中下载并部署 Overtone 运行库。"));
    }
    // 任务号由宿主检查，库名来自已验证的游戏绑定。
    let library = overtone_library(snapshot, mode)?;
    let mut result =
        json!({"pin":pin,"root":root,"library":library,"language":snapshot["overtoneLanguage"],"settings":snapshot["toolSettings"]});
    if pin["compiler"].is_object() {
        let file = &snapshot["overtoneCompiler"];
        if !absolute(file) {
            return Err(invalid("请先下载 DirectX Shader Compiler 并重新部署 Overtone。"));
        }
        result["compiler"] = file.clone();
    }
    Ok(result)
}

// 预检逐项取证，一项失败不能替另一个未检查的组件报告成功。
pub(crate) fn selected(part: &str, snapshot: &Value) -> io::Result<Value> {
    match part {
        "bunny" => bunny(snapshot),
        "library" => library(snapshot),
        "adapter" => config(snapshot),
        _ => addon_part(part, snapshot),
    }
}

// 插件和原生库都有独立的部署来源，不能借用单 DLL 模式的资源。
fn addon_part(part: &str, snapshot: &Value) -> io::Result<Value> {
    match part {
        "original" => original(snapshot),
        "package" => package(snapshot),
        "reshade" => reshade(snapshot),
        "native" => overtone_pin(snapshot),
        "overtone" => native(snapshot, query_mode(snapshot, Protocol::Native)?),
        _ => Err(invalid("未知的 3DMigoto 资源检查项。")),
    }
}

// 生成会话所需的最小字段集，未选中的工具配置不进入计划。
pub(crate) fn resources(mode: MigotoMode, snapshot: &Value) -> io::Result<Value> {
    match mode.protocol() {
        Protocol::Native => Ok(json!({"overtone":native(snapshot, mode)?})),
        Protocol::Addon => {
            let mut data = json!({"pkg":package(snapshot)?,"core":addon::core(snapshot, mode)?});
            // 不为手动安装生成托管字段，挂载层以字段是否存在区分来源。
            let managed = reshade(snapshot)?;
            if !managed.is_null() {
                data["reshade"] = managed;
            }
            Ok(json!({"original":data}))
        }
        Protocol::Proxy | Protocol::Adapter => {
            let mut data = json!({"library":library(snapshot)?,"settings":snapshot["toolSettings"]});
            if mode.protocol() == Protocol::Adapter {
                data["adapter"] = config(snapshot)?;
            }
            Ok(data)
        }
        Protocol::Importer => Err(invalid("未知的 DX12 部署模式。")),
    }
}
