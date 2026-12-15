//! 依赖报告与启动使用同一份草稿和部署快照。逐项返回证据，不启动游戏或修改玩家配置。
mod deployment;
#[cfg(test)]
mod tests;

use super::super::{RuntimeMode, config, environment, graphics, plan};
use super::{MigotoMode, dx12, entry, error, migoto, mount, path, probe, reshade, runtime_files, target_check, tools, windows};
use crate::server::game_launch::{arguments::Arguments, options::Launch};
use crate::server::migoto::{BridgeStrategy, Protocol};
use serde_json::{Value, json};
use std::{cell::OnceCell, io, path::Path};

pub(super) const VULKAN: &str = "未验证可用的 64 位 Vulkan 设备。";

// 只有明确的文字证据可展示。签名清单、挂载参数和内部文件投影不能进入界面。
fn item(id: &str, evidence: io::Result<Value>) -> Value {
    match evidence {
        Ok(Value::String(detail)) => json!({"id":id,"status":"verified","detail":detail}),
        Ok(_) => json!({"id":id,"status":"verified"}),
        Err(reason) => {
            // 探测被中断不能断言组件缺失；已确定的配置及文件错误保留原始原因。
            let status = match reason.kind() {
                io::ErrorKind::TimedOut | io::ErrorKind::Interrupted | io::ErrorKind::WouldBlock | io::ErrorKind::BrokenPipe => "unknown",
                _ => "missing",
            };
            json!({"id":id,"status":status,"detail":reason.to_string()})
        }
    }
}

fn summary(checks: Vec<Value>) -> Value {
    // 缺少证据的 unknown 与明确不可用的 missing 都不能交付启动。
    let ready = checks.iter().all(|row| row["status"] == "verified");
    json!({"ready":ready,"checks":checks})
}

// 本次预检不要求启用开关。旧快照可能没有能力表，显式空表则不允许选择任何协议。
fn backend(mode: MigotoMode, snapshot: &Value) -> io::Result<Value> {
    let mut request = json!({"mode":mode});
    if let Some(list) = snapshot.get("capabilities") {
        request["capabilities"] = list.clone();
    }
    windows::backend(&request)?;
    // 先验证来源声明。已部署内容在后面单独取证，旧文件不能授予模式资格。
    match mode.protocol() {
        Protocol::Importer => {
            if snapshot["importer"].as_str().unwrap_or_default().is_empty() {
                return Err(error("此游戏没有已登记的 DX11 3DMigoto 导入器。"));
            }
        }
        Protocol::Native => {
            runtime_files::selected("native", snapshot)?;
        }
        Protocol::Addon => {
            runtime_files::selected("original", snapshot)?;
        }
        _ => {
            runtime_files::selected("bunny", snapshot)?;
        }
    }
    Ok(Value::Null)
}

struct Request<'a> {
    input: &'a Value,
    launch: &'a Launch,
    config: &'a Value,
    resolved: OnceCell<io::Result<Value>>,
}

impl Request<'_> {
    fn files(&self) -> io::Result<&Value> {
        // 同一份报告里的入口和插件必须看到同一份登记结果。没有检查需求时不访问磁盘。
        let result = self.resolved.get_or_init(|| {
            let locked = self.input["lockedPrefix"].as_str().map(Path::new);
            let files = entry::resolve(&self.input["target"], self.launch, (RuntimeMode::Proton, locked))?;
            Ok(serde_json::to_value(files)?)
        });
        result.as_ref().map_err(|reason| io::Error::new(reason.kind(), reason.to_string()))
    }

    fn target(&self) -> io::Result<Value> {
        let target = &self.input["target"];
        if let Some(message) = self.input["migoto"]["targetError"].as_str() {
            return Err(error(message));
        }
        if target.is_null() {
            return Err(error("3DMigoto 需要已登记的 Windows 本体。"));
        }
        let mode = self.launch.migoto_mode;
        // 发行方协议无法传递 DX12 参数时，应先报告此限制，避免误报入口文件缺失。
        if mode.bridge_strategy()? == BridgeStrategy::Mounted {
            dx12::route(target)?;
        }
        let files = self.files()?;
        let mut input = json!({"target":target,"files":files,"mode":mode});
        // DX11 的发行方链会拒绝本体参数，外层包装器参数不属于本体。
        if mode.bridge_strategy()? == BridgeStrategy::Direct {
            input["args"] = json!(Arguments::tokenize(&self.launch.args)?.args);
            input["snapshot"] = self.input["migoto"].clone();
        }
        target_check(&input)
    }

    fn target_item(&self) -> Value {
        // 自定义入口与登记本体冲突时，保留两条真实路径供用户选择恢复登记入口。
        match self.target() {
            Ok(value) if value["entryConflict"].is_object() => json!({"id":"target","status":"missing",
                "detail":value["error"],"entryConflict":value["entryConflict"]}),
            other => item("target", other),
        }
    }

    fn dependencies(&self, checks: &mut Vec<Value>) {
        // 保持界面条目顺序，图形层共用同一份 Proton 解析结果。
        let runtime = &self.config["runtime"];
        let options = &runtime["proton"];
        let Ok(selected_runtime) = environment::mode(runtime) else { return };
        let proton = item(
            "proton",
            selected_runtime.component().and_then(|component| tools::executable_path(component, options, None)).map(|dir| json!(dir)),
        );
        checks.extend([self.target_item(), proton.clone()]);
        // 不启用容器时不能因为缺少 umu-run 阻止直启。
        if options["pressureVessel"] == true {
            checks.push(item("umu", selected_runtime.launcher().and_then(tools::program).map(|tool| json!(tool))));
        }
        let mode = self.launch.migoto_mode;
        checks.extend(graphics_items(mode, runtime, &proton));
        if mode.bridge_strategy().is_ok_and(|strategy| strategy == BridgeStrategy::Direct) {
            deployment::dx11(&self.input["migoto"], mode, checks);
        } else {
            checks.push(vulkan(&self.input["migoto"]["vulkan64"]));
            deployment::dx12(self, checks);
        }
    }
}

fn vulkan(status: &Value) -> Value {
    // 使用宿主实际枚举的 64 位设备状态，其他架构的设备不能作为证据。
    match status.as_str() {
        Some("available") => json!({"id":"vulkan64","status":"verified"}),
        Some("unavailable") => json!({"id":"vulkan64","status":"missing","detail":VULKAN}),
        _ => json!({"id":"vulkan64","status":"unknown","detail":VULKAN}),
    }
}

fn layer(kind: &str, proton: &Value, selection: &Value) -> io::Result<Value> {
    graphics::verify(&json!({"kind":kind,"proton":proton,"selection":selection}))
}

fn graphics_items(mode: MigotoMode, runtime: &Value, proton: &Value) -> Vec<Value> {
    // 报告和正式检查按同一顺序遍历资源。未启用的组件单独报告，不将其它层一并判定为缺失。
    let mut checks = Vec::new();
    for kind in &mode.definition().required {
        match super::contract::component(kind, runtime) {
            Ok(()) => checks.push(graphics_item(kind, runtime, proton)),
            Err(reason) => checks.push(item(kind, Err(reason))),
        }
    }
    checks
}

fn graphics_item(kind: &str, runtime: &Value, proton: &Value) -> Value {
    if proton["status"] != "verified" {
        // 没有可核对的内置目录，无法判断独立组件是否能覆盖对应架构。
        return json!({"id":kind,"status":"unknown"});
    }
    let result = tools::graphics(runtime, kind).and_then(|selected| layer(kind, &proton["detail"], &selected));
    item(kind, result)
}

pub(in crate::server::game_launch::runtime) fn report(input: &Value) -> io::Result<Value> {
    // 恢复草稿的缺省值和强制渲染开关，不把标准化后的字段写回档案。
    let profile = &input["profile"];
    let launch = config::read(profile)?;
    let config = config::normalize(profile, &launch)?;
    let runtime_mode = environment::mode(&config["runtime"])?;
    if runtime_mode.protocol() != RuntimeMode::Proton {
        return Ok(summary(vec![json!({"id":"runtime","status":"missing"})]));
    }
    let snapshot = &input["migoto"];
    let selected = backend(launch.migoto_mode, snapshot);
    let allowed = selected.is_ok();
    let mut checks = vec![item("backend", selected)];
    // 未登记模式不能触发探测命令、访问其他导入器或读取游戏文件。
    if allowed {
        let request = Request { input, launch: &launch, config: &config, resolved: OnceCell::new() };
        request.dependencies(&mut checks);
    }
    Ok(summary(checks))
}

pub(in crate::server::game_launch::runtime) fn verify(input: &Value) -> io::Result<Value> {
    if input["vulkan64"] != "available" {
        return Err(error(VULKAN));
    }
    // 独立的图形层检查没有活动加载器，须核对全部已登记组件。
    let files = &input["files"];
    for component in environment::graphics()?.components() {
        layer(&component.id, &files["proton"], &files["graphics"][&component.id])?;
    }
    Ok(Value::Null)
}

// 真实启动只验证当前加载器声明的组件，不能因其他模式缺少可选文件而阻塞。
pub(super) fn active(files: &Value, mode: MigotoMode) -> io::Result<()> {
    for id in &mode.definition().required {
        layer(id, &files["proton"], &files["graphics"][id])?;
    }
    Ok(())
}
