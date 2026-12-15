//! 只报告当前环境中明确验证的能力，不运行游戏、包装器或安装程序。

use super::{Detection, check_executable, getent_path, isolated_library, regular_file, resolve, run_probe, search_path};
use serde::Serialize;
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, ErrorKind, Read},
    os::{fd::OwnedFd, unix::net::UnixStream},
    path::Path,
    process::{Command, Stdio},
    time::Duration,
};

// 状态页的外部查询都需要预算，不能等坏掉的库或会话无限返回。
const TIMEOUT: Duration = Duration::from_millis(1500);

// 确认失败与缺少证据必须区分，界面不能把未知状态显示为缺失。
#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Available,
    Unavailable,
    Unknown,
}

impl Status {
    /// 只检查文件和执行权限；即使可执行也不代表能成功启动。
    fn executable<T>(result: &io::Result<T>) -> Self {
        match result {
            Ok(_) => Self::Available,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::PermissionDenied) => Self::Unavailable,
            Err(_) => Self::Unknown,
        }
    }

    /// 加载器找不到目标才是缺失，损坏的库或不完整的助手回执不提供证据。
    fn library(soname: &str) -> Self {
        match isolated_library(Path::new(soname), TIMEOUT) {
            Detection::Detected(()) => Self::Available,
            Detection::Unavailable(_) => Self::Unavailable,
            Detection::Unknown(_) | Detection::Error(_) => Self::Unknown,
        }
    }
}

// camelCase 和显式字段名是桌面助手的现有协议。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    libarchive: Status,
    vulkan: Status,
    bsdtar: Status,
    getent: Status,
    umu: Status,
    systemd_run: Status,
    systemctl: Status,
    systemd_user: Status,
    cgroup: Status,
    bwrap: Status,
    gamemode: Status,
    mangohud: Status,
    gamescope: Status,
    cp: Status,
}

/// 只确认宿主暴露 cgroup v2 接口，不推断用户是否有委派权限。
fn cgroup() -> Status {
    match regular_file(Path::new("/sys/fs/cgroup/cgroup.controllers")) {
        Ok(true) => Status::Available,
        Ok(false) => Status::Unavailable,
        Err(_) => Status::Unknown,
    }
}

/// 新旧 systemd 的前缀不同；只把明确的连接错误当作会话不可用。
fn known_bus_failure(line: &str) -> bool {
    let detail = ["Failed to connect to bus: ", "Failed to connect to user scope bus via local transport: "]
        .into_iter()
        .find_map(|prefix| line.strip_prefix(prefix));
    detail.is_some_and(|detail| {
        matches!(detail, "No medium found" | "No such file or directory" | "Connection refused" | "Permission denied")
            || detail.starts_with("$DBUS_SESSION_BUS_ADDRESS and $XDG_RUNTIME_DIR not defined")
    })
}

/// 失败诊断只读一次固定大小前缀；保留写端的后代不能阻塞读取。
fn bus_status(read: &mut UnixStream) -> io::Result<Status> {
    let mut bytes = [0; 4096];
    let len = read.read(&mut bytes)?;
    let known_failure = std::str::from_utf8(&bytes[..len]).is_ok_and(|text| text.lines().any(known_bus_failure));
    Ok(if known_failure { Status::Unavailable } else { Status::Unknown })
}

/// 只查询当前用户的管理器；丢弃可能包含私密值的会话环境。
fn query_systemd_user(program: &Path) -> io::Result<Status> {
    let (mut read, write) = UnixStream::pair()?;
    read.set_nonblocking(true)?;
    // 固定诊断语言和颜色，避免本地化或终端样式改变分类。
    let status = run_probe(
        Command::new(program)
            .args(["--user", "--no-pager", "--no-ask-password", "show-environment"])
            .env("LC_ALL", "C")
            .env("SYSTEMD_COLORS", "0")
            .stdout(Stdio::null())
            .stderr(Stdio::from(OwnedFd::from(write))),
        TIMEOUT,
    )?;
    match status.code() {
        Some(0) => Ok(Status::Available),
        Some(1) => bus_status(&mut read),
        // 被信号终止或返回其他应用错误不证明总线不可用。
        _ => Ok(Status::Unknown),
    }
}

/// 游戏执行器只搜索原宿主的绝对 PATH，不能从游戏工作目录解析包装器。
/// 只确认包装器能被宿主找到，不用游戏参数启动它。
fn game_program(name: &str, search: Option<&OsStr>) -> Status {
    let Some(path) = search else {
        return Status::Unknown;
    };
    let dirs = env::split_paths(path).filter(|dir| dir.is_absolute());
    Status::executable(&search_path(Path::new(name), dirs))
}

/// 与实际调用一致：发现首个固定位置的文件后，再检查该文件的执行权限。
fn getent() -> Status {
    match getent_path() {
        Ok(path) => Status::executable(&check_executable(path)),
        Err(e) if e.kind() == ErrorKind::NotFound => Status::Unavailable,
        Err(_) => Status::Unknown,
    }
}

fn collect(search: Option<&OsStr>) -> Snapshot {
    let resolve_program = |name| resolve(Path::new(name), search);
    let program = |name| Status::executable(&resolve_program(name));
    let systemctl = resolve_program("systemctl");
    // 只能在找到 systemctl 后验证总线，并且使用同一次解析选出的程序。
    let systemd_user = systemctl.as_deref().map_or(Status::Unknown, |path| query_systemd_user(path).unwrap_or(Status::Unknown));
    Snapshot {
        libarchive: Status::library("libarchive.so.13"),
        vulkan: Status::library("libvulkan.so.1"),
        bsdtar: program("bsdtar"),
        getent: getent(),
        umu: game_program("umu-run", search),
        systemd_run: program("systemd-run"),
        systemctl: Status::executable(&systemctl),
        systemd_user,
        cgroup: cgroup(),
        bwrap: game_program("bwrap", search),
        gamemode: game_program("gamemoderun", search),
        mangohud: game_program("mangohud", search),
        gamescope: game_program("gamescope", search),
        // Prefix 备份直接调用这个路径，不受 PATH 中的同名程序影响。
        cp: Status::executable(&check_executable(Path::new("/usr/bin/cp"))),
    }
}

/// 固定的只读查询；调用方不能提供程序、库、路径或参数。
pub fn ui_system_dependencies(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let desktop = args == [OsStr::new("desktop")];
    if !desktop && !args.is_empty() {
        return Err(io::Error::new(ErrorKind::InvalidInput, "系统依赖探测参数无效"));
    }
    let mut snapshot = serde_json::to_value(collect(env::var_os("PATH").as_deref()))?;
    // 原始 CLI 只报告真实探测，桌面额外区分已找到但未验证的组件。
    if desktop {
        super::evidence::desktop(&mut snapshot);
        // 只有桌面调用本身可以证明窗口运行时可用，命令行探测不推断其状态。
        if crate::server::window_operation_id().is_some() {
            snapshot["electron"] = serde_json::to_value(Status::Available)?;
        }
    }
    Ok(serde_json::to_writer(out, &snapshot)?)
}
