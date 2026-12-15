//! 通过 Cargo 构建的真实 App 检查只读系统探测，不启动 Core、Config 或 Database。

use anyhow::{Context, Result, ensure};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use serde_json::Value;
use std::{
    fs,
    io::{self, ErrorKind},
    os::unix::fs::PermissionsExt,
    path::Path,
    process::{Command, Output},
};

/// 使用 Cargo 构建的真实 App，即使测试清除了 PATH 也能启动助手。
fn helper(action: &str) -> Command {
    let mut command = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
    command.arg(action);
    command
}

/// 区分无法启动子进程与子进程返回错误退出码。
fn run(command: &mut Command) -> Result<Output> {
    command.output().with_context(|| format!("无法执行 {command:?}"))
}

fn successful_output(command: &mut Command) -> Result<Output> {
    let output = run(command)?;
    ensure!(output.status.success(), "{command:?} 退出状态 {}：{}", output.status, String::from_utf8_lossy(&output.stderr));
    Ok(output)
}

/// 成功回执只允许 stdout 上有完整 JSON；stderr 单独用于报告失败原因。
fn reply(command: &mut Command) -> Result<Value> {
    let output = successful_output(command)?;
    serde_json::from_slice(&output.stdout).with_context(|| format!("{command:?} 未返回合法 JSON"))
}

/// 夹具准备失败时保留具体文件名，以免误认为是探测错误。
fn write_fixture(path: &Path, text: &str) -> Result<()> {
    let written = fs::write(path, text);
    written.with_context(|| format!("无法写入夹具 {}", path.display()))
}

fn write_program_fixture(path: &Path, text: &str, mode: u32) -> Result<()> {
    write_fixture(path, text)?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))
        .with_context(|| format!("无法设置夹具 {} 的权限为 {mode:o}", path.display()))
}

/// 目录必须完全为空，而不是仅缺少已知的配置文件名。
fn assert_empty(path: &Path) -> Result<()> {
    let mut entries = path.read_dir().with_context(|| format!("无法读取测试目录 {}", path.display()))?;
    let first = entries.next().transpose()?;
    assert!(first.is_none(), "{} 有意外条目：{first:?}", path.display());
    Ok(())
}

/// 运行时使用独立配置目录，可以检查助手是否意外进入正常启动流程。
fn invoke(root: &Path, library: &Path) -> Result<Output> {
    let mut command = helper("--ssmt4-probe-library");
    command.arg(library).env("LC_ALL", "C").env("HOME", root).env("XDG_CONFIG_HOME", root.join("config"));
    run(&mut command)
}

#[test]
fn real_helper_loads_native_library_and_identifies_failures() -> Result<()> {
    let temp = tempfile::tempdir().context("无法创建运行库测试目录")?;
    let root = temp.path();
    let library = root.join("fixture with space.so");
    assert_eq!(invoke(root, &library)?.status.code(), Some(10));
    // 用同一 Rust 工具链生成最小本机动态库，避免依赖发行版提供的特定 soname。
    let source = root.join("empty.rs");
    write_fixture(&source, "")?;
    let compiler = std::env::var_os("RUSTC").unwrap_or_else(|| "rustc".into());
    successful_output(Command::new(compiler).arg("--crate-type=cdylib").arg(&source).arg("-o").arg(&library))?;
    let valid = invoke(root, &library)?;
    // 20 表示助手已完成装载和卸载，库构造函数也可能自行以 0 提前退出。
    assert_eq!(valid.status.code(), Some(20));
    assert!(valid.stdout.is_empty());
    // 相同路径换成损坏文件再启动，对应的退出码须与“找不到库”不同。
    write_fixture(&library, "broken ELF")?;
    assert_eq!(invoke(root, &library)?.status.code(), Some(12));
    assert!(!root.join("config").try_exists()?);
    assert!(!root.join(".SSMT4-Linux").try_exists()?);
    Ok(())
}

/// 即使资源目录、存储索引和桌面配置都未初始化，也能取得符合协议的只读快照。
#[test]
fn graphics_snapshot_does_not_bootstrap_user_storage() -> Result<()> {
    let home = tempfile::tempdir().context("无法创建图形快照测试目录")?;
    let root = home.path();
    let mut command = helper("ui-system-info");
    command
        .current_dir(root)
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_SESSION_TYPE", "x11")
        .env_remove("WAYLAND_DISPLAY");
    // 故意不给 Loader 可用的清单。可选图形探测失败不能清空会话和其他主机字段。
    let manifest = root.join("absent-icd.json");
    command.env("VK_DRIVER_FILES", &manifest).env("VK_ICD_FILENAMES", &manifest);
    let report = reply(&mut command)?;
    // 当前显示协议取自会话环境；Loader 没有设备并不否定这个独立的观测值。
    assert_eq!(report["display"], "X11");
    // 主机信息允许未知，但不能从回执中省略字段，否则客户端无法区分协议版本。
    for key in ["distribution", "vulkan"] {
        let value = report.get(key).expect("字段缺失与字段值为 null 不同");
        assert!(value.is_string() || value.is_null());
    }
    for key in ["vulkan32", "vulkan64"] {
        assert!(matches!(report[key].as_str(), Some("available" | "unavailable" | "unknown")));
    }
    assert!(report["gpus"].is_array());
    // 多余的动作也不能转入默认启动路径或打开资源目录。
    let invalid = run(command.arg("write"))?;
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    for path in ["config", ".SSMT4-Linux", ".ssmt4-linux-locations"] {
        assert!(!root.join(path).try_exists()?);
    }
    Ok(())
}

/// 独立 OpenGL 助手必须验证真实端点，不能用 EGL 的无头 Mesa 平台补齐报告。
#[test]
fn opengl_requires_a_live_display_without_accessing_user_storage() -> Result<()> {
    let home = tempfile::tempdir().context("无法创建 OpenGL 测试目录")?;
    let mut probe = helper("ui-opengl");
    // 不继承真实桌面端点，也不允许从宿主 PATH 找到外部探测工具。
    probe
        .env_clear()
        .current_dir(home.path())
        .env("HOME", home.path())
        .env("PATH", "")
        .env("XDG_RUNTIME_DIR", home.path())
        .env("EGL_PLATFORM", "surfaceless");
    let headless = successful_output(&mut probe)?;
    let report: Value = serde_json::from_slice(&headless.stdout).context("OpenGL 回执不是 JSON")?;
    assert_eq!(report, Value::Null);
    // 设置了名字或会话类型不代表连接真的可用，在两种端点都无效时依然返回同一个 JSON null。
    probe.env("WAYLAND_DISPLAY", "absent").env("DISPLAY", "invalid-display");
    let broken = successful_output(&mut probe)?;
    // 成功退出的 JSON null 明确表示未取得渲染信息，与助手退出失败区分。
    assert_eq!(broken.stdout, headless.stdout);
    let invalid = run(probe.arg("--Rust-logs-INVALID"))?;
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    // 即使参数看似日志开关，也不能初始化用户目录或写入应用日志。
    assert_empty(home.path())
}

/// 空 PATH 目录只影响由 PATH 控制的探测；固定系统路径和运行库仍取决于宿主。
fn assert_empty_path_report(report: &Value) {
    assert_eq!(report.as_object().expect("依赖状态对象").len(), 14);
    for key in ["bsdtar", "umu", "systemdRun", "systemctl", "bwrap", "gamemode", "mangohud", "gamescope"] {
        assert_eq!(report[key], "unavailable", "{key}");
    }
    for key in ["libarchive", "vulkan", "getent", "cgroup"] {
        assert!(matches!(report[key].as_str(), Some("available" | "unavailable" | "unknown")), "{key}");
    }
    assert_eq!(report["systemdUser"], "unknown");
}

/// 备份前缀使用固定路径；由内核检查有效执行权限，不运行真实的 cp。
fn fixed_copy_status() -> &'static str {
    let path = Path::new("/usr/bin/cp");
    let executable = fs::metadata(path).and_then(|file| {
        if !file.is_file() {
            return Err(ErrorKind::PermissionDenied.into());
        }
        accessat(CWD, path, Access::EXEC_OK, AtFlags::EACCESS).map_err(io::Error::from)
    });
    match executable {
        Ok(()) => "available",
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied) => "unavailable",
        Err(_) => "unknown",
    }
}

/// 夹具只接受固定的只读查询；参数传错时用不同退出码标记。
fn write_systemctl(path: &Path, body: &str) -> Result<()> {
    let script = format!("#!/bin/sh\n[ \"$*\" = '--user --no-pager --no-ask-password show-environment' ] || exit 99\n{body}\n");
    write_program_fixture(path, &script, 0o700)
}

#[test]
fn dependency_snapshot_checks_only_fixed_targets_without_bootstrapping_storage() -> Result<()> {
    let temp = tempfile::tempdir().context("无法创建依赖快照测试目录")?;
    let home = temp.path().join("home");
    let commands = temp.path().join("commands");
    fs::create_dir(&home).context("无法创建独立 HOME")?;
    fs::create_dir(&commands).context("无法创建命令夹具目录")?;
    let mut command = helper("ui-system-dependencies");
    // 工作目录刻意包含 commands/；相对 PATH 被错误采信时会找到已准备的包装器。
    command.current_dir(temp.path()).env("HOME", &home).env("XDG_CONFIG_HOME", home.join("config")).env("XDG_DATA_HOME", home.join("data"));
    let absent = reply(command.env("PATH", &commands))?;
    assert_empty_path_report(&absent);
    assert_eq!(absent["cp"], fixed_copy_status());
    // PATH 未设置表示无法判定搜索目标，不影响固定路径的 cp。
    let unset = reply(command.env_remove("PATH"))?;
    assert_eq!(unset["bsdtar"], "unknown");
    assert_eq!(unset["cp"], absent["cp"]);
    // 静态探测区分执行权限，但不验证夹具内容能实际运行。
    for (program, mode) in [("bsdtar", 0o700), ("umu-run", 0o700), ("bwrap", 0o600), ("getent", 0o700)] {
        let path = commands.join(program);
        write_program_fixture(&path, "fixture", mode)?;
    }
    // 误执行 PATH 中的 cp 时，夹具会在自身目录留下标记，不依赖继承 HOME。
    write_program_fixture(&commands.join("cp"), "#!/bin/sh\n: > \"${0%/*}/cp-was-run\"\n", 0o700)?;
    let systemctl = commands.join("systemctl");
    // show-environment 可以输出私密值；它不能混入 JSON 回执。
    write_systemctl(&systemctl, "printf 'PRIVATE_TEST=hidden\\n'")?;
    let active = reply(command.env("PATH", &commands))?;
    assert_eq!(active["bsdtar"], "available");
    assert_eq!(active["umu"], "available");
    assert_eq!(active["bwrap"], "unavailable");
    // getent 不从 PATH 解析，即使相同命令名的夹具可执行。
    assert_eq!(active["getent"], absent["getent"]);
    assert_eq!(active["cp"], absent["cp"]);
    assert_eq!(active["systemctl"], "available");
    assert_eq!(active["systemdUser"], "available");
    let relative = reply(command.env("PATH", "commands"))?;
    assert_eq!(relative["umu"], "unavailable");
    assert_eq!(relative["cp"], absent["cp"]);

    command.env("PATH", &commands);
    // 已知总线失败表示不可用，未识别的诊断只能报告未知。
    write_systemctl(&systemctl, "printf 'Failed to connect to bus: No medium found\\n' >&2; exit 1")?;
    assert_eq!(reply(&mut command)?["systemdUser"], "unavailable");
    write_systemctl(&systemctl, "printf 'unexpected error\\n' >&2; exit 1")?;
    assert_eq!(reply(&mut command)?["systemdUser"], "unknown");
    // CLI 不能接收调用方给出的额外探测目标。
    let invalid = run(command.env_remove("PATH").arg("/bin/sh"))?;
    assert!(!invalid.status.success());
    assert!(invalid.stdout.is_empty());
    assert!(!commands.join("cp-was-run").try_exists()?);
    assert_empty(&home)
}

/// 桌面入口一次取得组合快照。基础查询、图形查询与依赖查询不要求可用的用户数据布局。
#[test]
fn desktop_reports_are_complete_without_a_display_or_user_storage() -> Result<()> {
    let home = tempfile::tempdir()?;
    let query = |name| {
        let mut command = helper(name);
        command
            .arg("desktop")
            .current_dir(home.path())
            .env("HOME", home.path())
            .env("PATH", home.path())
            .env("XDG_CONFIG_HOME", home.path().join("config"))
            .env("SSMT4_NATIVE_LOG_PIPE", "1")
            .env("SSMT4_OPERATION_ID", "9b2bf259-8a8d-4a16-8ee4-ae9444018123")
            .env_remove("DISPLAY")
            .env_remove("WAYLAND_DISPLAY")
            .env("VK_DRIVER_FILES", home.path().join("missing.json"));
        reply(&mut command)
    };
    let info = query("ui-host-info")?;
    assert!(info["memory"].is_u64() && info["selection"].is_array());
    assert!(info["native"]["gpus"].is_array());
    let gl = info.get("gl").context("桌面快照缺少独立 OpenGL 回执")?;
    assert!(gl.is_null());
    // 当前窗口是唯一可确认的运行时，未发现的宿主工具不应复用它的状态。
    let tools = query("ui-system-dependencies")?;
    assert_eq!(tools["electron"], "available");
    assert_ne!(tools["umu"], "available");
    assert_empty(home.path())
}
