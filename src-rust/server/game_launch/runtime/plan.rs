//! 启动计划由宿主根据已验证的目标、运行环境和参数构造。普通预览不需要工作进程。
use super::{
    RuntimeMode, bridge, config, entry, environment, graphics,
    tools::{self, path},
    windows,
};
use crate::server::game_launch::{arguments::Arguments, options::MigotoMode};
use rustix::fs::Access;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io, path::Path};

// 游戏要使用的确切开关由活动资源声明。冲突项只从传给游戏的参数中删除。
pub(super) fn renderer(mut args: Vec<String>, extra: &str, flag: &str) -> io::Result<Vec<String>> {
    let policy = environment::graphics()?;
    if !crate::server::migoto::valid_renderer_argument(flag) {
        return Err(io::Error::other("缺少有效的游戏渲染参数，请更新资源。"));
    }
    let extra = Arguments::extra(extra)?;
    // 先合并玩家设置，再保证只交付一次资源声明的开关。
    args.extend(extra);
    args.retain(|arg| !policy.conflicts(arg) && !arg.split('=').next().unwrap_or("").eq_ignore_ascii_case(flag));
    args.push(flag.to_owned());
    Ok(args)
}

// 包装器也能引用目录，但它的选项不参与图形 API 的选择。
fn argv(input: &Value, (config, mode): (&Value, MigotoMode), files: &Value) -> io::Result<Arguments> {
    let mut parsed = Arguments::tokenize(config["launch"]["args"].as_str().unwrap_or_default())?;
    let sidecar = windows::sidecar(&input["target"], files);
    let game = if sidecar { &input["target"]["gameDir"] } else { &files["cwd"] };
    let policy = environment::graphics()?;
    parsed.expand(
        |key| environment::declared_argument(key).unwrap_or(false),
        |key| {
            let component = policy.component(key, &config["runtime"]);
            lookup(key, (files, game), component)
        },
    )?;
    let flag = input.get("rendererArgument");
    let args = render_args(parsed.args, (&config["runtime"], mode), flag)?;
    if sidecar {
        check_publisher(&input["target"], &args)?;
    }
    Ok(Arguments { wrap: parsed.wrap, args })
}

// 发行方路径的游戏目录可能与实际执行的启动器目录不同。
fn lookup(key: &str, (files, game): (&Value, &Value), component: Option<&str>) -> Option<String> {
    // 只有兼容层参与时才存在图形组件。原生游戏不能回退到当前工作目录。
    environment::argument_slot(key, (files, game))
        .ok()
        .flatten()
        .or_else(|| files["proton"].is_string().then(|| graphics::directory(files, component?)).flatten())
}

// 兼容层的通用强制选项先应用，资源显式指定的渲染模式具有最终优先级。
fn render_args(mut args: Vec<String>, (runtime, mode): (&Value, MigotoMode), flag: Option<&Value>) -> io::Result<Vec<String>> {
    let policy = environment::graphics()?;
    if let Some(argument) = policy.forced(runtime)?
        && !args.iter().any(|arg| arg == argument)
    {
        args.push(argument.to_owned());
    }
    let Some(flag) = flag else { return Ok(args) };
    policy.require(&mode.definition().graphics_api, runtime, environment::Route::Direct)?;
    renderer(args, "", flag.as_str().unwrap_or_default())
}

// 发行方入口没有通用的游戏参数转发协议。用户包装命令仍可作用于外层进程。
fn check_publisher(target: &Value, args: &[String]) -> io::Result<()> {
    let name = target["prefixLauncher"]["name"].as_str().unwrap_or_default();
    if target["launcher"].is_string() {
        return Err(io::Error::other(format!("请移除额外的 Windows 启动前置，通过“{name}”开始游戏。")));
    }
    if !args.is_empty() {
        return Err(io::Error::other(format!("请清空游戏启动参数并关闭强制 DX12，通过“{name}”开始游戏。")));
    }
    Ok(())
}

// 单个工具名按宿主 PATH 解析，带路径的工具必须由用户给出绝对地址。
fn wrapper(wrap: &mut [String]) -> io::Result<()> {
    let Some(name) = wrap.first_mut() else { return Ok(()) };
    let invalid = || io::Error::other("启动参数中的包装程序不可执行。");
    let resolved = if !name.is_empty() && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.+-".contains(&c)) {
        tools::program(name)?
    } else {
        entry::file(Path::new(name), Access::EXEC_OK).ok_or_else(invalid)?
    };
    *name = resolved.to_str().ok_or_else(invalid)?.to_owned();
    Ok(())
}

fn invoke(result: &mut Value, target: &Value, mut parsed: Arguments) -> io::Result<()> {
    wrapper(&mut parsed.wrap)?;
    let mut command: Vec<Value> = parsed.wrap.into_iter().map(Value::String).collect();
    let proton = result["proton"].is_object();
    result["commandRole"] = json!(if proton || !command.is_empty() { "launcherOrWrapper" } else { "application" });
    let runtime = proton.then(|| append_runtime(result, &mut command)).transpose()?;
    // Bridge 只替换 Windows 参数段，不能移动包装程序或兼容层。
    let start = command.len();
    if let Some(argv) = result["bridge"]["argv"].as_array() {
        command.extend(argv.iter().cloned());
    } else {
        append_entry(result, target, &mut command)?;
        command.extend(parsed.args.into_iter().map(Value::String));
    }
    if let Some(runtime) = runtime {
        // 注册表复用这一段实际的兼容层命令，跳过外层的图形和性能包装器。
        result["proton"]["entry"] = json!(&command[runtime..start]);
        result["windowsArgv"] = json!(&command[start..]);
    }
    result["command"] = Value::Array(command);
    Ok(())
}

// 保留兼容层在命令中的下标。暂存图形组件后，宿主据此替换临时 Proton 路径。
fn append_runtime(result: &mut Value, command: &mut Vec<Value>) -> io::Result<usize> {
    command.extend(result["proton"]["wrapperCommands"].as_array().into_iter().flatten().cloned());
    let index = command.len();
    result["runtimeIndex"] = json!(index);
    if let Some(umu) = result["proton"].get("umu") {
        command.push(umu.clone());
    } else {
        command.extend([
            json!(path(&result["files"]["proton"]).join(path(&result["proton"]["executable"]))),
            json!(environment::authority()?.argument()),
        ]);
    }
    Ok(index)
}

// 额外的 Windows 前置程序来自已验证的安装规则，不能从玩家参数中解析。
fn append_entry(result: &Value, target: &Value, command: &mut Vec<Value>) -> io::Result<()> {
    let exe = &result["files"]["executable"];
    if let Some(extra) = target["launcher"].as_str().filter(|s| !s.is_empty()) {
        if !result["proton"].is_object() {
            return Err(io::Error::other("此启动前置需要 Proton 运行环境。"));
        }
        let launcher = path(&target["gameDir"]).join(extra);
        entry::file(&launcher, Access::READ_OK).ok_or_else(|| io::Error::other("缺少启动前置，请检查游戏设置中的风控处理。"))?;
        command.extend([json!(launcher), json!(windows::windows_path(path(exe)))]);
    } else {
        command.push(exe.clone());
    }
    Ok(())
}

// 安装在 C 盘的程序依赖安装时的盘符映射，不允许通过草稿切换到其它前缀。
pub(super) fn prefix<'a>(input: &'a Value, files: &Value, config: &'a Value) -> io::Result<&'a Path> {
    // 租约和登记以精确的规范路径为准，不再次沿用户给出的链接查找。
    let managed = path(&input["target"]["prefix"]);
    let locked = input["lockedPrefix"].as_str().map(Path::new);
    if files["entryInPrefix"] == true {
        if environment::mode(&config["runtime"])?.protocol() == RuntimeMode::Native || locked.is_some_and(|dir| dir != managed) {
            return Err(io::Error::other("此主程序需要使用安装时的受管 Wine Prefix 和 Proton。"));
        }
        return Ok(managed);
    }
    // 普通游戏以锁定路径为准。没有租约时，预览才需要回退到草稿和登记值。
    let draft = path(&config["launch"]["prefix"]);
    Ok(locked.or_else(|| (!draft.as_os_str().is_empty()).then_some(draft)).unwrap_or(managed))
}

pub(super) fn build(input: &Value, inherited: BTreeMap<String, String>, execute: bool) -> io::Result<Value> {
    // 所有文件、命令和环境变量都从这一份快照生成，执行器不再读取磁盘上的配置。
    let profile = &input["profile"];
    let launch = config::read(profile)?;
    let config = config::normalize(profile, &launch)?;
    let selected = bridge::select(input, &config)?;
    let target = &input["target"];
    let mode = RuntimeMode::from_profile(profile);
    let locked = input["lockedPrefix"].as_str().map(Path::new);
    let mut files = serde_json::to_value(entry::resolve(target, &launch, (mode, locked))?)?;
    let prefix = prefix(input, &files, &config)?;
    let proton = if mode == RuntimeMode::Native { Value::Null } else { tools::prepare(&config["runtime"], prefix, &mut files)? };
    let mut parsed = argv(input, (&config, launch.migoto_mode), &files)?;
    // 读取显示器提示后再清除私有环境，避免将桌面通信字段传给游戏。
    let display = tools::resolution(&config, inherited.get("SSMT4_GAME_DISPLAY_SIZE"))?;
    // 档案会保留上次的模式，不能用它激活已经关闭的加载器变量。
    let scope = environment::Scope::selected(input, selected);
    let mut result = environment::build((&config, target), (&files, scope), inherited)?;
    result["config"] = config;
    result["files"] = files;
    result["proton"] = proton;
    if execute {
        result["scripts"] = entry::scripts(&launch)?;
    }
    if mode == RuntimeMode::Proton {
        // 环境合成已使用本次解析的前缀和运行工具。注册表和启动命令必须复用同一身份。
        result["proton"]["registryCommands"] = windows::registry(input, &result)?;
        result["resolution"] = display;
    }
    // 只有明确启用的会话才会使用附加参数，普通启动不解释未使用的 Mod 偏好。
    if let Some(mode) = selected {
        bridge::attach(&mut result, input, (mode, std::mem::take(&mut parsed.args)))?;
    }
    invoke(&mut result, target, parsed)?;
    Ok(result)
}

pub(super) fn preview(plan: &Value) -> io::Result<Value> {
    // 引号只用于显示。真实进程收到逐项的 argv，不会解析这段预览文字。
    let display = |v: &Value| {
        let s = v.as_str().ok_or_else(|| io::Error::other("启动配置字段类型或选项无效。"))?;
        let literal = !s.is_empty() && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_./:+-".contains(&c));
        Ok::<_, io::Error>(if literal { s.to_owned() } else { serde_json::to_string(s)? })
    };
    let args = plan["command"].as_array().into_iter().flatten().map(display).collect::<io::Result<Vec<_>>>()?;
    let command = args.join(" ");
    // 与执行器回执使用相同的容量上限。
    if command.len() > 16 * 1024 * 1024 {
        return Err(io::Error::other("启动回执超过限制。"));
    }
    Ok(json!({"command":command}))
}
