//! 挂载工具只接收参数数组。预检与游戏共用同一视图和目录绑定规则。
use super::*;
use crate::server::migoto::Protocol;
use std::{ffi::OsStr, process::Command};

// 保留原有用户规则，追加本次会话覆盖项。
fn append(env: &Value, key: &str, (tail, separator): (&str, &str)) -> String {
    env[key].as_str().filter(|s| !s.is_empty()).into_iter().chain([tail]).collect::<Vec<_>>().join(separator)
}

pub(super) fn compiler(plan: &Value) -> io::Result<Value> {
    let bridge = &plan["bridge"];
    let paths = &bridge["paths"];
    let layout = migoto::artifacts::importer_layout()?;
    let name = &layout.compiler;
    let target = path(&plan["files"]["prefix"]).join("pfx/drive_c/windows/system32").join(name);
    // 直启注册表步骤初始化前缀以后，才允许将现有编译器位置换成签名副本。
    if entry::file(&target, Access::READ_OK).is_none() {
        return Err(error(&format!("兼容层前缀缺少已登记的 {name}，无法为加载器选择编译器。")));
    }
    // 只读映射私有副本，不替换 Prefix 或游戏本体中的文件。
    let source = path(&paths["libraries"]).join(name);
    let mut command = json!([
        tools::program("bwrap")?,
        "--bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--ro-bind",
        source,
        target,
        "--ro-bind",
        bridge["ini"],
        paths["ini"]
    ]);
    let args = command.as_array_mut().expect("参数数组");
    // 扫描和管理页使用相同的禁用目录匹配规则。
    let mods = &paths["mods"];
    let hidden = runtime_files::query("hidden", &json!({"source":mods}))?;
    mask(args, &hidden, path(mods));
    args.push(json!("--"));
    args.extend(plan["command"].as_array().into_iter().flatten().cloned());
    // 注册表命令已经执行完毕，覆盖项只交付最终游戏。
    let keys = super::super::environment::bridge()?;
    let rule = format!("{}=n", layout.compiler_override);
    let mut env = json!({(keys.overrides.clone()):append(&plan["env"], &keys.overrides, (&rule, ";"))});
    // 嵌套容器按只读路径名单导出配置，其余用户挂载顺序不变。
    if plan["proton"]["umu"].is_string() {
        let ro = &keys.read;
        env[ro] = json!(append(&plan["env"], ro, (bridge["runtimeDir"].as_str().unwrap_or_default(), ":")));
    }
    Ok(json!({"command":command,"env":env}))
}

// 只检查启用目录，已禁用内容在视图顶层以空目录遮蔽。
pub(super) fn assets(input: &Value) -> io::Result<Value> {
    let root = path(&input["directory"]);
    if !root.is_absolute() || root.canonicalize()? != root {
        return Err(error("DX12 资源目录不能包含链接。"));
    }
    // 使用显式栈，资源目录深度不消耗相同数量的调用栈。
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        // 禁用项列表仅适用于工作区顶层，同名的内部目录仍要核验。
        let hidden = if dir == root { &input["hidden"] } else { &Value::Null };
        inspect_directory(&dir, hidden, &mut pending)?;
    }
    Ok(Value::Null)
}

// 目录可能在发现和出栈之间被替换，逐级禁止链接并以已打开的描述符枚举。
fn inspect_directory(dir: &Path, hidden: &Value, pending: &mut Vec<PathBuf>) -> io::Result<()> {
    use crate::server::filesystem::{descriptor, open_existing};
    let handle = open_existing(dir).map_err(|_| error("DX12 资源目录不能包含链接。"))?;
    for item in fs::read_dir(descriptor(&handle))? {
        let item = item?;
        if skipped(&item, hidden) {
            continue;
        }
        inspect(&item, dir, pending)?;
    }
    Ok(())
}

fn skipped(item: &fs::DirEntry, hidden: &Value) -> bool {
    hidden.as_array().into_iter().flatten().any(|name| name.as_str() == item.file_name().to_str())
}

fn inspect(item: &fs::DirEntry, dir: &Path, pending: &mut Vec<PathBuf>) -> io::Result<()> {
    let kind = item.file_type()?;
    if kind.is_dir() {
        pending.push(dir.join(item.file_name()));
    } else if !kind.is_file() {
        return Err(error("DX12 Mod 目录及其内容必须是实际的目录或文件，不能包含链接。"));
    }
    Ok(())
}

// 挂载空文件系统隐藏禁用包，原目录保持原样。
fn mask(args: &mut Vec<Value>, names: &Value, root: &Path) {
    for name in names.as_array().into_iter().flatten() {
        args.extend([json!("--tmpfs"), json!(root.join(path(name)))]);
    }
}

// 写回范围由暂存阶段给出，每个目录经过与本次加载器相同的核对。
fn bindings(args: &mut Vec<Value>, stage: &Value, mode: MigotoMode) -> io::Result<()> {
    let runtime = path(&stage["runtime"]);
    let root = path(&stage["root"]);
    let hidden = &stage["hidden"];
    let mods = path(&stage["mods"]);
    // 同一个工作区在任务目录和渲染器目录中都必须遮蔽禁用包。
    if stage["shaders"].is_string() {
        let layout = mode.definition().proxy()?;
        args.extend([
            json!("--ro-bind"),
            stage["mods"].clone(),
            json!(runtime.join(&layout.mods)),
            json!("--ro-bind"),
            stage["shaders"].clone(),
            json!(runtime.join(&layout.shaders)),
        ]);
        mask(args, hidden, &runtime.join(&layout.mods));
    }
    mask(args, hidden, mods);
    // 缓存允许持久写回，外部插件目录保持只读。
    if let Some(cache) = stage.get("cache") {
        args.extend([json!("--bind"), cache.clone(), json!(root.join("plugin-cache"))]);
    }
    if let Some(addon) = stage.get("addon") {
        args.extend([json!("--ro-bind"), addon["directory"].clone(), json!(root.join("addon-base"))]);
    }
    Ok(())
}

// 计划与当前目录必须使用相同的挂载协议，不能拿其他工作区的槽位进行复核。
fn kind(plan: &Value, mode: MigotoMode) -> io::Result<&'static str> {
    match (mode.protocol(), plan["overtone"].is_object(), plan["original"].is_object()) {
        (Protocol::Native, true, false) => Ok(if plan["overtone"]["compiler"].is_null() { "native" } else { "native-compiler" }),
        (Protocol::Addon, false, true) => Ok(if plan["original"]["reshade"].is_object() { "addon-managed" } else { "addon" }),
        (Protocol::Proxy | Protocol::Adapter, false, false) => Ok("proxy"),
        _ => Err(error("挂载计划与已登记的加载器协议不匹配。")),
    }
}

// 文件列表只包含经登记的叶名称。附加宿主用独立列表核对已有代理的冲突。
struct MountedFiles<'a> {
    marker: &'a str,
    files: Vec<&'a str>,
    directories: Vec<&'a str>,
    host: [&'a str; 5],
}

impl MountedFiles<'_> {
    fn new(mode: MigotoMode, kind: &str) -> io::Result<Self> {
        let entry = mode.definition();
        let none = [""; 5];
        if let Some(proxy) = &entry.mount()?.proxy {
            return Ok(Self {
                marker: &proxy.library,
                files: vec![&proxy.library, &entry.config],
                directories: vec![&proxy.mods, &proxy.shaders],
                host: none,
            });
        }
        if let Some(native) = &entry.mount()?.native {
            let mut files: Vec<_> = native.libraries.iter().map(String::as_str).collect();
            if kind == "native-compiler" {
                files.push(migoto::artifacts::compiler_library()?);
            }
            return Ok(Self { marker: &native.libraries[0], files, directories: Vec::new(), host: none });
        }
        let addon = entry.addon()?;
        let session = migoto::artifacts::session()?;
        Ok(Self {
            marker: &session.config,
            files: Vec::new(),
            directories: Vec::new(),
            host: [&addon.host_library, &addon.host_config, &addon.state, &addon.cache, &addon.engine_state],
        })
    }
}

fn script(input: &Value, target: &Value, loader: MigotoMode) -> io::Result<Vec<Value>> {
    let (plan, stage, tools) = (&input["plan"], &input["stage"], &input["tools"]);
    // 入口必须能表示为绑定根下的相对路径。
    let app = path(&plan["entry"]).strip_prefix(path(target)).map_err(|_| error("DX12 游戏入口位于挂载目录外。"))?;
    // 位置参数与私有挂载脚本的固定契约一致，用户游戏参数不会由 shell 解释。
    // 可选字段缺失时仍保留空参数，避免后面的命令发生移位。
    let string = |v: &Value| json!(v.as_str().unwrap_or_default());
    // 用预检时已经选定的加载器重新查询槽位，不能直接执行来自请求的文件清单。
    let kind = kind(plan, loader)?;
    let files = MountedFiles::new(loader, kind)?;
    let [plugin, _, folder] = migoto::artifacts::addon_files()?;
    let session = migoto::artifacts::session()?;
    let args = json!([
        "--",
        tools["bash"],
        input["script"],
        stage["body"],
        stage["runtime"],
        stage["view"],
        target,
        app,
        plan["bodyIdentity"],
        plan["entryIdentity"],
        tools["mergerfs"],
        tools["mount"],
        tools["stat"],
        tools["unshare"],
        tools["setpriv"],
        rustix::process::getuid().as_raw().to_string(),
        rustix::process::getgid().as_raw().to_string(),
        kind,
        string(&stage["addon"]["iniPath"]),
        string(&stage["engineIni"]),
        string(&stage["clientIdentity"]),
        plugin,
        folder,
        session.config,
        session.log,
        files.marker,
        loader.definition().slots.join("\n"),
        files.files.join("\n"),
        files.directories.join("\n"),
        files.host[0],
        files.host[1],
        files.host[2],
        files.host[3],
        files.host[4]
    ]);
    Ok(serde_json::from_value(args)?)
}

// 所有 DX12 协议的工作区都从任务定位。原版插件挂载独立核心，原生库使用自己的库目录。
pub(super) fn workspace(plan: &Value, stage: &mut Value) -> io::Result<()> {
    if let Some(library) = plan["overtone"].get("library") {
        assets(&json!({"directory":library}))?;
        return Ok(());
    }
    if let Some(core) = plan["original"].get("core") {
        stage["mods"] = core["mods"].clone();
    } else {
        let data = path(&plan["dataDir"]).canonicalize()?;
        let paths = runtime_files::query("layout", &json!({"dataDir":data,"taskId":plan["taskId"],"workspace":plan["workspace"]}))?;
        stage["mods"] = paths["mods"].clone();
        stage["shaders"] = paths["shaders"].clone();
        assets(&json!({"directory":stage["shaders"]}))?;
    }
    // 隐藏禁用项的同时只核验实际挂载的子树。
    stage["hidden"] = runtime_files::query("hidden", &json!({"source":stage["mods"]}))?;
    if !plan["original"].is_object() {
        assets(&json!({"directory":stage["mods"],"hidden":stage["hidden"]}))?;
    }
    Ok(())
}

// 和能力探测共用工具定位、脚本、目录身份及挂载参数，不从游戏配置读取系统工具路径。
pub(super) fn launch(input: &Value, worker: &Command) -> io::Result<Value> {
    let mut request = input.clone();
    request["tools"] = probe::tools()?;
    request["script"] = json!(probe::script(path(&input["stage"]["root"]))?);
    command(&request, Some(worker))
}

pub(super) fn command(input: &Value, worker: Option<&Command>) -> io::Result<Value> {
    let plan = &input["plan"];
    let stage = &input["stage"];
    // 原版需要同时隔离配置根，其他后端只覆盖程序所在目录。
    let target = plan["original"].get("client").unwrap_or(&plan["body"]);
    // 工具链在私有用户命名空间内建立视图，挂载脚本在启动游戏前恢复原身份。
    let mut result = json!([
        input["tools"]["bwrap"],
        "--unshare-user",
        "--uid",
        "0",
        "--gid",
        "0",
        "--cap-add",
        "CAP_SYS_ADMIN",
        "--cap-add",
        "CAP_SETFCAP",
        "--bind",
        "/",
        "/",
        "--dev-bind",
        "/dev",
        "/dev",
        "--chdir",
        "/",
        "--clearenv",
        "--setenv",
        "PATH",
        "/usr/bin:/bin",
        "--bind",
        target,
        stage["body"],
        "--ro-bind",
        stage["runtime"],
        stage["runtime"]
    ]);
    let args = result.as_array_mut().expect("参数数组");
    let loader: MigotoMode = serde_json::from_value(plan["loader"].clone())?;
    bindings(args, stage, loader)?;
    // 会话总线向 scope 提供用户 systemd 连接。
    session_environment(args, &input["env"]);
    if let Some(worker) = worker {
        worker_environment(args, worker)?;
    }
    args.extend(script(input, target, loader)?);
    // 正式挂载降权后执行宿主指定的入口。只有探测请求提供自带的测试命令。
    if let Some(worker) = worker {
        args.extend(worker_arguments(worker)?);
    } else {
        args.extend(input["command"].as_array().into_iter().flatten().cloned());
    }
    Ok(result)
}

// 只转交原生助手显式设置的值。已移除的旧选择令牌不能进入新进程。
fn worker_environment(args: &mut Vec<Value>, worker: &Command) -> io::Result<()> {
    for (key, value) in worker.get_envs().filter_map(|(key, value)| Some((key, value?))) {
        args.extend([json!("--setenv"), worker_text(key)?, worker_text(value)?]);
    }
    Ok(())
}

fn worker_arguments(worker: &Command) -> io::Result<Vec<Value>> {
    std::iter::once(worker.get_program()).chain(worker.get_args()).map(worker_text).collect()
}

// 拒绝无法用挂载参数契约无损传递的路径或环境值。
fn worker_text(part: &OsStr) -> io::Result<Value> {
    part.to_str().map(|value| json!(value)).ok_or_else(|| error("挂载助手的路径或环境值不是 UTF-8。"))
}

// 挂载请求只允许打开本机会话所需的两项环境值。
fn session_environment(args: &mut Vec<Value>, env: &Value) {
    for field in ["XDG_RUNTIME_DIR", "DBUS_SESSION_BUS_ADDRESS"] {
        if let Some(value) = env[field].as_str()
            && !value.is_empty()
        {
            args.extend([json!("--setenv"), json!(field), json!(value)]);
        }
    }
}
