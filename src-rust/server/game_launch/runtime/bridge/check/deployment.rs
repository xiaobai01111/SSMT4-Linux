//! 只检查选定协议的部署；单个组件的失败不能覆盖其他组件的实测结果。
use super::super::contract::checked_bridge;
use super::*;
use crate::server::migoto::Protocol;

pub(super) fn dx11(snapshot: &Value, mode: MigotoMode, checks: &mut Vec<Value>) {
    let mut input = json!({"dataDir":snapshot["dataDir"],"taskId":snapshot["taskId"],"importer":snapshot["importer"],"mode":mode});
    // 对部署的 Bridge 和 XXMI 分开取证。预检不做自动修复。
    input["kind"] = json!("bridge");
    let executable = migoto::dx11::check(&input).and_then(checked_bridge);
    checks.push(item("bridge", executable));
    input["kind"] = json!("libraries");
    checks.push(item("libraries", migoto::dx11::check(&input)));
    checks.push(namespace_check());
}

// 工具存在但进程未能给出可用证据时保留 unknown，避免误报用户没有安装。
fn namespace_check() -> Value {
    match probe::namespace() {
        Ok(false) => json!({"id":"namespace","status":"unknown","detail":"无法通过 bwrap 建立挂载命名空间。"}),
        other => item("namespace", other.map(|_| Value::Null)),
    }
}

fn adapter(snapshot: &Value) -> io::Result<Value> {
    let source = runtime_files::selected("adapter", snapshot)?;
    // 只显示从配置原文实测的摘要，不能借用主 DLL 的检查结论。
    Ok(runtime_files::query("adapter", &source)?["digest"].clone())
}

// 普通模式和适配模式共享代理库，但不共享对适配包的检查结果。
fn library(snapshot: &Value, mode: MigotoMode) -> io::Result<Value> {
    let mut source = runtime_files::selected("library", snapshot)?;
    source["mode"] = json!(mode);
    runtime_files::query("projectbunny", &source)?;
    Ok(Value::Null)
}

// 检查项目使用已经选定的加载器标识，避免借用其他模式的文件声明。
fn snapshot_for_mode(snapshot: &Value, mode: MigotoMode) -> Value {
    let mut request = snapshot.clone();
    request["mode"] = json!(mode);
    request
}

// WWMI 实测核心目录是单独一条证据，不能由插件包的摘要推断。
fn core(snapshot: &Value, mode: MigotoMode) -> io::Result<Value> {
    Ok(runtime_files::query("core", &snapshot_for_mode(snapshot, mode))?["root"].clone())
}

fn original(snapshot: &Value) -> io::Result<Value> {
    let source = runtime_files::selected("package", snapshot)?;
    let input = json!({"source":source["root"],"sha256":source["runtimeSha256"]});
    Ok(runtime_files::query("addon", &input)?["digest"].clone())
}

fn overtone(snapshot: &Value, mode: MigotoMode) -> io::Result<Value> {
    let source = runtime_files::selected("overtone", &snapshot_for_mode(snapshot, mode))?;
    mount::assets(&json!({"directory":source["library"]}))?;
    // 运行库和可选编译器全部通过才显示该版本。
    let input = json!({"source":source["root"],"pin":source["pin"],"compiler":source["compiler"],"mode":mode});
    runtime_files::query("overtone", &input)?;
    Ok(source["pin"]["version"].clone())
}

// 与启动时环境合成顺序相同，玩家最后一次显式指定的路径覆盖宿主继承值。
fn override_path(launch: &Value) -> io::Result<Value> {
    let key = &environment::bridge()?.addon;
    let selected = launch["env"].as_array().into_iter().flatten().rfind(|row| row["key"] == *key);
    Ok(selected.map(|row| row["value"].clone()).unwrap_or_else(|| json!(std::env::var(key).ok())))
}

fn reshade_version(request: &Request<'_>) -> io::Result<Value> {
    let files = request.files()?;
    let snapshot = &request.input["migoto"];
    let managed = runtime_files::selected("reshade", snapshot)?;
    // 只使用租约、草稿和登记依次决定的前缀，手动插件才读取外部路径覆盖项。
    let prefix = plan::prefix(request.input, files, request.config)?;
    let mode = request.launch.migoto_mode;
    let mut input = json!({"executable":files["executable"],"prefix":prefix,"gameDir":request.input["target"]["gameDir"],
        "session":snapshot[&mode.definition().argument_field],"managed":managed,"mode":mode});
    if managed.is_null() {
        input["baseOverride"] = override_path(&request.config["launch"])?;
    }
    Ok(reshade::inspect("reshade-verify", &input)?["version"].clone())
}

fn resources(request: &Request<'_>, checks: &mut Vec<Value>) {
    let snapshot = &request.input["migoto"];
    // 宿主拒绝了部署收据，不能通过扫描遗留文件将其改判为已部署。
    if let Some(message) = snapshot["deploymentError"].as_str() {
        checks.push(item("deployment", Err(error(message))));
        return;
    }
    let mode = request.launch.migoto_mode;
    match mode.protocol() {
        Protocol::Native => checks.push(item("overtone", overtone(snapshot, mode))),
        Protocol::Addon => {
            checks.push(item("wwmiDx12", original(snapshot)));
            checks.push(item("wwmi", core(snapshot, mode)));
            checks.push(item("reshade", reshade_version(request)));
        }
        _ => {
            checks.push(item("projectbunny", library(snapshot, mode)));
            if mode.protocol() == Protocol::Adapter {
                checks.push(item("zzmidx12", adapter(snapshot)));
            }
        }
    }
}

pub(super) fn dx12(request: &Request<'_>, checks: &mut Vec<Value>) {
    // Bridge 自身的可读性、包内容和系统的挂载能力是三项独立条件。
    let source = path(&request.input["migoto"]["options"]["executable"]);
    checks.push(item("bridge", runtime_files::bridge(source).and_then(checked_bridge)));
    resources(request, checks);
    checks.push(item("mount", probe::mount_mode(request.launch.migoto_mode).map(|()| Value::Null)));
}
