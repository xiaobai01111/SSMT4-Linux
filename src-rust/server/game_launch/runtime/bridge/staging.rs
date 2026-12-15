//! 只在真实会话内创建 DX12 视图。目录所有权贯穿整个挂载周期，失败路径和正常退出共用清理。
mod original;
#[cfg(test)]
mod tests;
use super::*;
use crate::server::{development, filesystem, migoto::Protocol};
use std::{
    env,
    fs::File,
    io::Write,
    os::unix::fs::OpenOptionsExt,
    process::{Command, Stdio},
};
use tempfile::TempDir;

fn invalid() -> io::Error {
    error("DX12 会话暂存路径无效。")
}

// 只允许计划生成时的规范 UUID 路径，不允许通过相对路径或附加子目录指定暂存根。
fn reserve(bridge: &Value) -> io::Result<TempDir> {
    let root = path(&bridge["root"]);
    let text = root.to_str().and_then(|p| p.strip_prefix("/tmp/ssmt4-dx12-")).ok_or_else(invalid)?;
    let id = Uuid::parse_str(text).map_err(|_| invalid())?;
    if id.get_version_num() != 4 || id.to_string() != text {
        return Err(invalid());
    }
    let directory = root.join("bridge");
    // 实际写入的名称由宿主固定，核对计划的命令也确实指向这一份配置。
    if path(&bridge["directory"]) != directory
        || path(&bridge["path"]) != directory.join(contract::FILE)
        || path(&bridge["argv"][0]) != directory.join("ssmt4-bridge.exe")
    {
        return Err(invalid());
    }
    session::reserve(root).map_err(|e| io::Error::new(e.kind(), "无法独占创建 DX12 会话暂存目录。"))
}

// 仅在本次独占目录内创建新文件。若磁盘写入失败，任何部分内容都不得交付挂载。
pub(super) fn write(file: &Path, data: &[u8], mode: u32) -> io::Result<()> {
    let mut output = File::options().create_new(true).write(true).mode(mode).open(file)?;
    output.write_all(data)
}

fn text(value: &Value) -> io::Result<&[u8]> {
    value.as_str().map(str::as_bytes).ok_or_else(invalid)
}

fn setup(root: &Path, bridge: &Value) -> io::Result<Value> {
    for name in ["runtime", "body", "view", "bridge"] {
        fs::create_dir(root.join(name))?;
    }
    // Bridge 与游戏的合并视图分开，游戏目录中的同名程序无法遮蔽它。
    let dir = root.join("bridge");
    runtime_files::copy_bridge(path(&bridge["source"]), &dir)?;
    contract::compatible(&dir.join("ssmt4-bridge.exe"))?;
    write(&dir.join(contract::FILE), &contract::encode(&bridge["config"])?, 0o400)?;
    Ok(json!({"root":root,"runtime":root.join("runtime"),"body":root.join("body"),"view":root.join("view")}))
}

fn native(root: &Path, source: &Value, mode: MigotoMode) -> io::Result<()> {
    let input = json!({"source":source["root"],"pin":source["pin"],"compiler":source["compiler"],"mode":mode});
    runtime_files::stage("overtone", &input, &root.join("runtime"))?;
    // 只将本次设置与日志放入临时目录，玩家的原生库归安装任务所有。
    let layout = mode.definition().native()?;
    let config = root.join(&layout.state).join(&layout.configuration);
    fs::create_dir_all(config.parent().ok_or_else(invalid)?)?;
    let settings = reshade::inspect("overtone-ini", source)?;
    write(&config, text(&settings)?, 0o600)?;
    Ok(())
}

fn proxy(runtime: &Path, dx12: &Value, mode: MigotoMode) -> io::Result<()> {
    // 适配器模板来自本次摘要核验的同一份正文。
    let layout = mode.definition().proxy()?;
    let ini = migoto::ini::dx12(dx12)?;
    let mut library = dx12["library"].clone();
    library["mode"] = json!(mode);
    runtime_files::stage("projectbunny", &library, runtime)?;
    for name in [&layout.mods, &layout.shaders] {
        fs::create_dir(runtime.join(name))?;
    }
    write(&runtime.join(&mode.definition().config), text(&ini)?, 0o400)?;
    Ok(())
}

fn prepare(plan: &Value) -> io::Result<(TempDir, Value)> {
    let bridge = &plan["bridge"];
    let dx12 = &plan["dx12"];
    let owner = reserve(bridge)?;
    let mut stage = setup(owner.path(), bridge)?;
    let mode: MigotoMode = serde_json::from_value(dx12["loader"].clone())?;
    match mode.protocol() {
        Protocol::Addon => original::prepare(plan, (owner.path(), &mut stage), mode)?,
        Protocol::Native => native(owner.path(), &dx12["overtone"], mode)?,
        Protocol::Proxy | Protocol::Adapter => proxy(path(&stage["runtime"]), dx12, mode)?,
        Protocol::Importer => return Err(invalid()),
    }
    // 在获取工具之前验证实际工作区和禁用项，任何冲突都须先于进程启动。
    mount::workspace(dx12, &mut stage)?;
    Ok((owner, stage))
}

fn mount_args(dx12: &Value, stage: Value, session: &Path) -> io::Result<Vec<String>> {
    // 由当前宿主自身执行降权后的 scope 入口，不接受计划里提供的工具、脚本或解释器。
    let mut worker = Command::new(env::current_exe()?);
    worker.env_clear().env("HOME", filesystem::user_home()?).args(["game-runtime-worker", "scope"]).arg(session);
    // 已固定的 Runtime 选择必须越过 bwrap 的环境清理，由组内工作器继续使用。
    filesystem::runtime::release::pass_selection(&mut worker)?;
    development::pass_worker_resources(&mut worker)?;
    let session_bus =
        json!({"XDG_RUNTIME_DIR":env::var("XDG_RUNTIME_DIR").ok(),"DBUS_SESSION_BUS_ADDRESS":env::var("DBUS_SESSION_BUS_ADDRESS").ok()});
    let request = json!({"plan":dx12,"stage":stage,"env":session_bus});
    Ok(serde_json::from_value(mount::launch(&request, &worker)?)?)
}

fn execute(args: &[String], input: &Value) -> io::Result<Value> {
    let (exe, argv) = args.split_first().ok_or_else(invalid)?;
    // 作用域所需设置由 bwrap 参数恢复。挂载进程不得继承用户游戏环境和预加载变量。
    let request = serde_json::to_vec(input)?;
    let mut child = Command::new(exe).current_dir("/").env_clear().args(argv).stdin(Stdio::piped()).spawn()?;
    let sent = child.stdin.take().expect("已配置挂载输入管道").write_all(&request);
    // 工具可能在读取请求前已经发现了冲突，保留其退出码比管道关闭更有诊断价值。
    let status = child.wait()?;
    let outcome = probe::outcome(status.code().map(i64::from))?;
    sent?;
    Ok(outcome)
}

pub(in crate::server::game_launch::runtime) fn mounted(input: &Value, session: &Path) -> io::Result<Value> {
    let plan = &input["plan"];
    let (owner, stage) = prepare(plan)?;
    // 调试测试可在不提供真实会话时检查失败路径，但不能由此启动挂载。
    if !session.is_absolute() {
        return Err(invalid());
    }
    original::cache(&stage)?;
    let args = mount_args(&plan["dx12"], stage, session)?;
    let result = execute(&args, input);
    // 退出并回收后，外层工作进程才会在宿主视图执行后置脚本。
    let cleanup = owner.close();
    let value = result?;
    cleanup?;
    Ok(value)
}

// 调试测试只消费本次独占的临时目录。发布构建中没有单独的暂存入口。
#[cfg(debug_assertions)]
pub(in crate::server::game_launch::runtime) fn staging_fixture(plan: &Value) -> io::Result<Value> {
    let (owner, stage) = prepare(plan)?;
    let _root = owner.keep();
    Ok(stage)
}
