//! 仅解释宿主冻结的执行计划及进程回执。查询不会运行命令、写前缀或修改注册表。
#[cfg(test)]
mod tests;

use crate::server::{
    filesystem::{descriptor, open_existing},
    proton::Kind,
};
use regex::Regex;
use serde_json::{Value, json};
use std::{fs, io, os::unix::fs::MetadataExt, path::Path, sync::LazyLock};

fn invalid() -> io::Error {
    io::Error::other("游戏执行阶段请求无效。")
}

// 启动计划生成时已通过 entry::scripts 解析脚本。这里只传递单一程序路径，不接受命令文本或额外参数。
fn script(steps: &mut Vec<Value>, path: &Value, stage: &str) -> io::Result<()> {
    if path.is_null() {
        return Ok(());
    }
    let file = path.as_str().filter(|s| Path::new(s).is_absolute() && !s.contains('\0')).ok_or_else(invalid)?;
    steps.push(json!({"stage":stage,"command":[file],"failure":stage}));
    Ok(())
}

// 图形组件暂存后，兼容层入口可能已改为本次私有副本。不能再从玩家草稿或原工具目录读取。
fn runtime(proton: &Value) -> io::Result<&[Value]> {
    // 冻结的计划保留组件身份，检测入口是否仍属于本次所选的执行方案。
    let entry = proton["entry"].as_array().ok_or_else(invalid)?;
    let program = entry.first().and_then(Value::as_str).ok_or_else(invalid)?;
    if !Path::new(program).is_absolute() {
        return Err(invalid());
    }
    match entry.as_slice() {
        [_] if proton["umu"] == program => Ok(entry),
        [_, arg] if proton["umu"].is_null() => {
            let kind = Kind::resolve(proton["component"].as_str().ok_or_else(invalid)?)?;
            let expected = kind.executable().ok_or_else(invalid)?;
            if Path::new(program).ends_with(expected) && arg == super::environment::authority()?.argument() {
                Ok(entry)
            } else {
                Err(invalid())
            }
        }
        _ => Err(invalid()),
    }
}

// windows::registry 决定导入和应用版本的顺序。执行器不得把游戏包装器或 DLL 覆盖带到这两个命令。
fn registry_args(args: &Value) -> io::Result<(&[Value], &'static str)> {
    let args = args.as_array().ok_or_else(invalid)?;
    if args.first().and_then(Value::as_str) != Some(r"C:\windows\system32\reg.exe") {
        return Err(invalid());
    }
    // 仅接受已生成的两种注册表操作，不能把任意参数当作一条 Windows 命令。
    let failure = match args.as_slice() {
        [_, verb, file] if verb == "import" && file.is_string() => "import",
        [_, verb, _, _, _, _, _, _, _, _] if verb == "add" => "version",
        _ => return Err(invalid()),
    };
    Ok((args, failure))
}

fn registry(steps: &mut Vec<Value>, proton: &Value) -> io::Result<()> {
    let entry = runtime(proton)?;
    let log = &super::environment::diagnostics()?.redirect.switch;
    if proton["umu"].is_null() {
        steps.push(json!({"stage":"registry","action":"prefix"}));
    }
    // 注册表与主程序共享工具和前缀。仅注册表关闭独立 Proton 日志。
    let commands = proton["registryCommands"].as_array().filter(|items| (1..=2).contains(&items.len())).ok_or_else(invalid)?;
    for args in commands {
        let (args, failure) = registry_args(args)?;
        let command = entry.iter().chain(args).collect::<Vec<_>>();
        steps.push(json!({"stage":"registry","command":command,"env":{(log):"0"},"failure":failure}));
    }
    Ok(())
}

fn plan(input: &Value) -> io::Result<Value> {
    let mut steps = vec![];
    script(&mut steps, &input["pre"], "pre_script")?;
    // 本地导入的游戏须在前置脚本之后重新检查盘符和可执行位。
    if input["proton"].is_null() && input["importRoot"].is_string() {
        steps.push(json!({"stage":"pre_script","action":"files"}));
    }
    // DX11 需要通知仍持有租约的宿主。DX12 的暂存已在进入隔离组之前完成。
    if input["bridge"] == true && input["dx12"] != true {
        steps.push(json!({"stage":"preparation","action":"ready"}));
    }
    if !input["proton"].is_null() {
        registry(&mut steps, &input["proton"])?;
    }
    Ok(Value::Array(steps))
}

fn cleanup(input: &Value) -> io::Result<Value> {
    let mut steps = vec![];
    // 正常退出、游戏返回非零和主动停止都可能需要清理，准备阶段失败则不执行。
    if input["cleanup"] == true {
        script(&mut steps, &input["post"], "post_script")?;
    }
    Ok(Value::Array(steps))
}

fn prefix_dir(input: &Value, root: &Path, managed: bool) -> io::Result<fs::File> {
    if !root.is_absolute() {
        return Err(prefix_error(managed));
    }
    let dir = open_existing(root).map_err(|_| prefix_error(managed))?;
    let meta = dir.metadata()?;
    // 设备号和 inode 以十进制文本传递，避免被 JavaScript 浮点数舍入。
    let number = |key: &str| input[key].as_str()?.parse::<u64>().ok();
    if number("device") != Some(meta.dev()) || number("inode") != Some(meta.ino()) || fs::read_link(descriptor(&dir))? != root {
        return Err(prefix_error(managed));
    }
    Ok(dir)
}

fn prefix_error(managed: bool) -> io::Error {
    io::Error::other(if managed {
        "Proton 直启的 pfx 必须指向安装时的受管 Wine Prefix。"
    } else {
        "Proton 直启的 pfx 必须是目录或指向当前 Wine Prefix。"
    })
}

fn prefix(input: &Value) -> io::Result<Value> {
    let root = Path::new(input["prefix"].as_str().ok_or_else(invalid)?);
    let managed = input["entryInPrefix"] == true;
    // 工作器持有原目录直到创建链接结束。宿主拒绝任何一级链接和已换入的目录。
    let dir = prefix_dir(input, root, managed)?;
    let link = descriptor(&dir).join("pfx");
    // 仅缺失时允许工作器在自身打开的同一个目录内补固定的 "." 链接。
    match fs::symlink_metadata(&link) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(json!(true)),
        Err(e) => Err(e),
        Ok(entry) if existing_prefix(&entry, (&link, root), managed) => Ok(json!(false)),
        Ok(_) => Err(prefix_error(managed)),
    }
}

// 悬空链接或指向其他前缀的链接都占用了名称，不能补写或覆盖。
fn existing_prefix(entry: &fs::Metadata, (link, root): (&Path, &Path), managed: bool) -> bool {
    if entry.is_symlink() {
        return link.canonicalize().is_ok_and(|path| path == root);
    }
    !managed && entry.is_dir()
}

fn status(value: &Value) -> io::Result<String> {
    // 工作器只报告退出码、信号或已识别的固定提示，不回显进程输出。
    static TEXT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^(?:[0-9]{1,3}|SIG[A-Z0-9]{1,16}|\?)(?: · (?:缺少共享库|权限不足|磁盘空间不足|无法连接图形会话|Vulkan 初始化失败))?$")
            .expect("进程退出状态")
    });
    if let Some(code) = value.as_u64().filter(|code| *code <= 255) {
        return Ok(code.to_string());
    }
    value.as_str().filter(|s| s.len() < 96 && TEXT.is_match(s)).map(str::to_owned).ok_or_else(invalid)
}

fn payload(input: &Value, status: &str) -> String {
    let bridge = &input["bridge"];
    // 不能只凭退出码归因 UMU，必须同时有相应工具和 Wine 采集证据。
    if input["umu"] == true && input["umuImportFailed"] == true {
        return format!("兼容层加载依赖 DLL 失败（{status}）。请在运行日志中查看缺失的 DLL，并检查动态库覆盖设置。");
    }
    if !bridge.is_object() {
        return format!("游戏启动命令非正常退出（{status}）。");
    }
    if bridge["publisherBody"] == true {
        return format!("3DMigoto Bridge 官方启动链失败（{status}）。请查看 Bridge 日志，并确认部署的是支持官方启动器的新版 Bridge。");
    }
    // 兼容层只能交付末级退出状态，无法推断是 Bridge 拒绝配置还是游戏自身失败。
    if bridge["schemaVersion"] == 4 {
        let api = bridge["backend"].as_str().unwrap_or_default();
        return format!("{api} Bridge 或游戏启动失败（{status}）。请检查日志并确认已部署支持 TOML v4 的桥接器。");
    }
    if bridge["schemaVersion"] == 2 {
        return format!("DX12 3DMigoto Bridge 或游戏退出失败（{status}）。请检查日志及 Bridge 版本是否支持 DX12 配置。");
    }
    format!("3DMigoto Bridge 启动失败（{status}）。请检查日志，并确认已重新部署支持 DX11 配置 v3 的 Bridge。")
}

fn failure(input: &Value) -> io::Result<Value> {
    let stage = input["failure"].as_str().ok_or_else(invalid)?;
    let status = status(&input["status"])?;
    let message = match stage {
        "pre_script" => format!("游戏启动前脚本失败。 ({status})"),
        "post_script" => format!("游戏启动后脚本失败。 ({status})"),
        "version" => format!("无法设置游戏的 Windows 版本（{status}）。"),
        "import" => format!("导入游戏注册表文件失败（{status}）。"),
        "payload" => payload(input, &status),
        _ => return Err(invalid()),
    };
    Ok(Value::String(message))
}

pub(super) fn inspect(op: &str, input: &Value) -> io::Result<Value> {
    // 未创建进程时没有退出码，系统错误类别仍由执行器单独上报。
    match op {
        "execution-failure" if input["failure"] == "spawn" => Ok(json!("启动本机进程失败，请检查路径和执行权限。")),
        "execution-plan" => plan(input),
        "execution-cleanup" => cleanup(input),
        "execution-prefix" => prefix(input),
        "execution-failure" => failure(input),
        _ => Err(invalid()),
    }
}
