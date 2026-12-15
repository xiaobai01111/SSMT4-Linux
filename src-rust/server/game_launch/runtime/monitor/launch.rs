//! 从即将交付给游戏的启动计划提取生命周期字段与单行快照，不再读取保存的草稿。
mod native;
mod snapshot;
#[cfg(test)]
mod tests;

use serde_json::{Value, json};

fn architecture() -> &'static str {
    // 延续现有日志中的架构标识，使同一设备在迁移前后仍可比较。
    match std::env::consts::ARCH {
        "x86_64" => "x64",
        "x86" => "ia32",
        "aarch64" => "arm64",
        other => other,
    }
}

fn prefix_kind(files: &Value, launch: &Value) -> &'static str {
    if !present(&files["prefix"]) {
        return "none";
    }
    // 官方启动器的入口随托管前缀走，即使草稿还保留自定义路径。
    if files["entryInPrefix"] != true && present(&launch["prefix"]) { "custom" } else { "managed" }
}

fn present(value: &Value) -> bool {
    value.as_str().is_some_and(|s| !s.is_empty())
}

fn graphics(fields: &mut Value, plan: &Value) {
    let files = &plan["files"];
    fields["protonDirectoryName"] = snapshot::program_name(&files["proton"]);
    // 未能解析历史上下文时不猜测暂存状态，也不读取全部继承环境。
    if let Ok(policy) = super::super::environment::authority() {
        fields["stagedProton"] = json!(plan["env"][policy.tool()] != files["proton"]);
    }
    // 这里描述启动选择。组件是否实际加载只能由运行时自报证明。
    let Ok(graphics) = super::super::environment::graphics() else { return };
    for component in graphics.components() {
        let kind = &component.id;
        let selected = &files["graphics"][kind];
        let mode = match (!component.matches(&plan["config"]["runtime"]), selected.is_object()) {
            (true, _) => "disabled",
            (false, true) => "selected",
            (false, false) => "bundled",
        };
        fields[format!("{kind}Mode")] = json!(mode);
        if present(&selected["version"]) {
            fields[format!("{kind}Selection")] = selected["version"].clone();
        }
    }
}

pub(super) fn prepare(plan: &mut Value, settings: &Value, target: &Value) -> (Value, Vec<Value>) {
    // 采集通道不可用时不改变子进程的输出量，仍保留可用的启动快照。
    let mut fields =
        if settings["captureOutputs"] == false { json!({"captureUnavailable":true}) } else { native::configure(plan, settings) };
    let files = &plan["files"];
    let launch = &plan["config"]["launch"];
    fields["runtime"] = plan["config"]["runtime"]["mode"].clone();
    fields["kernelRelease"] = json!(rustix::system::uname().release().to_string_lossy());
    fields["architecture"] = json!(architecture());
    fields["executableName"] = snapshot::program_name(&files["executable"]);
    fields["argumentCount"] = json!(plan["command"].as_array().map_or(0, |args| args.len().saturating_sub(1)));
    fields["customEnvironmentCount"] = json!(launch["env"].as_array().map_or(0, Vec::len));
    fields["prefixKind"] = json!(prefix_kind(files, launch));
    // 包装器 PID 只能标识实际启动的命令，不能推出容器内的进程身份。
    fields["commandRole"] = plan["commandRole"].clone();
    if plan["proton"].is_object() {
        graphics(&mut fields, plan);
    }
    // 手动选择其他主程序时，已登记版本不能充当该文件的版本。
    if present(&target["version"]) && (files["entryInPrefix"] == true || !present(&launch["executable"])) {
        fields["applicationVersion"] = target["version"].clone();
    }
    let events = snapshot::events(plan, &fields["requested"]);
    (fields, events)
}
