//! 依赖报告通过正式启动的挂载协议验证能力，探测期间只接触自己的临时文件。
use super::{MigotoMode, dx12, error, mount, tools::program};
use crate::server::migoto::Protocol;
use crate::server::system::run_command;
use rustix::{
    fs::{Access, AtFlags, CWD, accessat},
    process::{getgid, getuid},
};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

#[cfg(test)]
mod tests;

const TIMEOUT: Duration = Duration::from_millis(3500);
const MOUNT_FAILED: &str = "无法建立 DX12 3DMigoto 会话，请检查用户命名空间、FUSE 和 mergerfs。";

pub(super) fn namespace() -> io::Result<bool> {
    // 实际进入只读命名空间，安装了 bwrap 并不意味着当前用户可用。
    let mut command = Command::new(program("bwrap")?);
    command.current_dir("/").env_clear().args(["--ro-bind", "/", "/", "--", "/usr/bin/true"]);
    let status = run_command(&mut command, Stdio::null(), TIMEOUT)?;
    Ok(status.success())
}

pub(super) fn tools() -> io::Result<Value> {
    // 挂载脚本必须能恢复非零的桌面用户与组，工具目录来自宿主环境。
    if getuid().as_raw() == 0 || getgid().as_raw() == 0 {
        return Err(error("DX12 3DMigoto 需要非 root 的桌面会话。"));
    }
    // 探测与实际启动共享同一组宿主工具的绝对路径。
    let mut resolved = json!({});
    for name in ["bwrap", "mergerfs", "unshare", "setpriv", "bash", "mount", "stat"] {
        resolved[name] = serde_json::to_value(program(name)?)?;
    }
    accessat(CWD, "/dev/fuse", Access::READ_OK | Access::WRITE_OK, AtFlags::empty())
        .map_err(|_| error("DX12 3DMigoto 需要可读取和写入的 /dev/fuse。"))?;
    Ok(resolved)
}

pub(super) fn script(root: &Path) -> io::Result<PathBuf> {
    // 与宿主一起编译，测试与发布使用相同脚本，不依赖外部可写目录中的源码。
    let file = root.join("dx12-mount.sh");
    super::staging::write(&file, include_str!("dx12-mount.sh").as_bytes(), 0o400)?;
    Ok(file)
}

pub(super) fn outcome(code: Option<i64>) -> io::Result<Value> {
    // 游戏失败和是否允许执行后置脚本分别报告。信号退出不能视为正常完成。
    let detail = match code {
        Some(status @ 20..=22) => return Ok(json!({"failed":status != 20, "cleanup":status != 22})),
        Some(23) => "已登记游戏入口在 DX12 暂存期间发生变化，请重新检查游戏安装。",
        Some(24) => "DX12 会话中缺少已准备的配置或运行库；游戏未启动。",
        Some(25) => "托管 ReShade 暂存期间遇到游戏文件冲突，未覆盖任何文件。",
        Some(26) => "DX12 会话文件绑定挂载失败；游戏未启动。",
        _ => MOUNT_FAILED,
    };
    Err(error(detail))
}

// 客户端层级由同一声明定位。合成目录用于探测，不读取真实游戏或外部核心。
fn body_relative(mode: MigotoMode) -> io::Result<PathBuf> {
    let mut relative = PathBuf::new();
    if mode.protocol() == Protocol::Addon {
        for _ in 0..crate::server::migoto::registry::layout()?.client_depth {
            relative.push("bin");
        }
    }
    Ok(relative)
}

fn prepare_addon(root: &Path, runtime: &Path, mode: MigotoMode) -> io::Result<()> {
    use crate::server::migoto::{artifacts, registry};
    let paths = mode.definition().addon()?;
    let [plugin, _, folder] = artifacts::addon_files()?;
    let session = artifacts::session()?;
    // 合成副本提供与正式挂载同样的配置和日志槽位。
    let state = root.join(&paths.state);
    fs::create_dir(&state)?;
    let nested = runtime.join(body_relative(mode)?);
    fs::create_dir_all(nested.join(folder).join(&paths.cache))?;
    fs::create_dir(root.join("plugin-cache"))?;
    let engine = runtime.join(&registry::layout()?.engine_config);
    fs::create_dir_all(engine.parent().ok_or_else(|| error(MOUNT_FAILED))?)?;
    for file in [
        nested.join(&session.config),
        nested.join(&session.log),
        nested.join(plugin),
        state.join(&session.log),
        state.join(&paths.engine_state),
        engine,
    ] {
        fs::write(file, "read")?;
    }
    Ok(())
}

fn prepare(root: &Path, mode: MigotoMode) -> io::Result<()> {
    // 绑定目标、FUSE 视图和来源必须互不重叠。占位文件只用于检查可见性。
    for name in ["body", "runtime", "view", "probe"] {
        fs::create_dir(root.join(name))?;
    }
    let body = root.join("probe").join(body_relative(mode)?);
    fs::create_dir_all(&body)?;
    fs::write(body.join("probe.exe"), [])?;
    // 各协议只为自身声明的挂载对象建立占位。
    let runtime = root.join("runtime");
    match mode.protocol() {
        Protocol::Addon => prepare_addon(root, &runtime, mode)?,
        Protocol::Native => {
            for name in &mode.definition().native()?.libraries {
                fs::write(runtime.join(name), "read")?;
            }
            fs::write(runtime.join(crate::server::migoto::artifacts::compiler_library()?), "read")?;
        }
        _ => {
            let layout = mode.definition().proxy()?;
            fs::write(runtime.join(&layout.library), "read")?;
            fs::write(runtime.join(&mode.definition().config), "read")?;
            for name in [&layout.mods, &layout.shaders] {
                fs::create_dir(runtime.join(name))?;
            }
        }
    }
    Ok(())
}

fn probe_plan(root: &Path, mode: MigotoMode) -> io::Result<(Value, Value, PathBuf)> {
    use std::os::unix::fs::MetadataExt;
    let client = root.join("probe");
    let relative = body_relative(mode)?;
    let body = client.join(&relative);
    let target = json!({"gameDir":client,"entry":relative.join("probe.exe")});
    let files = json!({"executable":body.join("probe.exe"), "cwd":body});
    // 与真实启动共用入口身份核对及挂载脚本的完整位置参数。
    let mut plan = dx12::entry_info(&target, &files, mode)?;
    let mut stage = json!({"root":root,"runtime":root.join("runtime"),"body":root.join("body"),"view":root.join("view")});
    if mode.protocol() == Protocol::Native {
        plan["overtone"] = json!({"compiler":true});
    }
    if mode.protocol() == Protocol::Addon {
        let identity = client.symlink_metadata()?;
        plan["original"] = json!({"client":client});
        stage["clientIdentity"] = json!(format!("{}:{}", identity.dev(), identity.ino()));
        stage["engineIni"] = json!(crate::server::migoto::registry::layout()?.engine_config);
    }
    Ok((plan, stage, body))
}

// 从降权后的视图读取该协议需要的第一个文件。
fn marker(mode: MigotoMode) -> io::Result<&'static str> {
    match mode.protocol() {
        Protocol::Addon => Ok(&crate::server::migoto::artifacts::session()?.config),
        Protocol::Native => Ok(&mode.definition().native()?.libraries[0]),
        _ => Ok(&mode.definition().proxy()?.library),
    }
}

fn arguments(root: &Path, tools: &Value, mode: MigotoMode) -> io::Result<Vec<String>> {
    let (plan, stage, body) = probe_plan(root, mode)?;
    // 降权后必须能同时读取只读分支和写回正文分支。路径单独作为参数传入。
    let check = r#"[[ "$EUID" != 0 && $(<"$1/$2") == read ]]; printf write > "$3/written"; exit 20"#;
    let command = json!([tools["bash"], "-ec", check, "mount-probe", body, marker(mode)?, root.join("probe")]);
    let input = json!({"plan":plan, "stage":stage, "tools":tools, "command":command, "script":script(root)?});
    Ok(serde_json::from_value(mount::command(&input, None)?)?)
}

fn run(root: &Path, args: &[String]) -> io::Result<()> {
    let (program, args) = args.split_first().ok_or_else(|| error(MOUNT_FAILED))?;
    let mut command = Command::new(program);
    // 探测不创建游戏组。超时回收进程组，独立 PID 命名空间确保 FUSE 后代一并退场。
    command.current_dir("/").env_clear().args(["--unshare-pid", "--die-with-parent"]).args(args);
    // 保留超时分类，依赖报告可区分探测未完成和环境明确不可用。
    let status = run_command(&mut command, Stdio::null(), TIMEOUT).map_err(|cause| io::Error::new(cause.kind(), MOUNT_FAILED))?;
    verify(root, status.code().map(i64::from))
}

fn verify(root: &Path, code: Option<i64>) -> io::Result<()> {
    let result = outcome(code)?;
    // 必须在宿主视图看到回写，不能只相信探测命令的退出状态。
    if result["failed"] != false || fs::read(root.join("probe/written")).map_err(|_| error(MOUNT_FAILED))? != b"write" {
        return Err(error(MOUNT_FAILED));
    }
    Ok(())
}

pub(super) fn mount(overtone: bool) -> io::Result<()> {
    let mode = MigotoMode::for_protocol(if overtone { Protocol::Native } else { Protocol::Proxy })?;
    mount_mode(mode)
}

pub(super) fn mount_mode(mode: MigotoMode) -> io::Result<()> {
    let tools = tools()?;
    // 在短路径下独占创建探测目录，任何提前返回都由析构回收。
    let owner = tempfile::Builder::new().prefix("ssmt4-dx12-").permissions(fs::Permissions::from_mode(0o700)).tempdir_in("/tmp")?;
    let root = owner.path();
    let result = prepare(root, mode)
        .map_err(|_| error("无法准备 DX12 挂载探测文件。"))
        .and_then(|()| arguments(root, &tools, mode))
        .and_then(|args| run(root, &args));
    // 成功也要确认清理完成；探测本身失败时保留原始错误。
    let cleanup = owner.close();
    result.and(cleanup)
}
