//! 组内执行器先登记 cgroup，组外执行器确认登记后才交付启动计划。
use super::*;
use std::{thread, time::Duration};

fn unavailable() -> io::Error {
    io::Error::other(UNAVAILABLE)
}

fn location(path: &Path) -> io::Result<Location> {
    let name = path.file_name().and_then(|n| n.to_str()).ok_or_else(unavailable)?;
    let token = canonical_token(name).map_err(|_| unavailable())?.to_owned();
    Ok(Location { token, path: path.into() })
}

// 租约从宿主传给外层执行器一次。下一次 exec 时必须关闭，以免游戏或后置脚本的后代续持登记。
pub(in crate::server::game_launch) fn own(session: &Path) -> io::Result<()> {
    let fd = env::var("SSMT4_GAME_OWNER_FD").ok().and_then(|s| s.parse::<i32>().ok()).filter(|fd| *fd >= 3);
    let Some(fd) = fd else {
        return if cfg!(debug_assertions) { Ok(()) } else { Err(unavailable()) };
    };
    private(session)?;
    // 对照实际文件身份而非路径文本，拒绝被替换的会话登记。
    let owner = fs::symlink_metadata(session.join("owner"))?;
    let actual = fs::metadata(format!("/proc/self/fd/{fd}"))?;
    if (actual.dev(), actual.ino()) != (owner.dev(), owner.ino()) {
        return Err(unavailable());
    }
    // fd 已验证为本次继承的租约，这里只改变 exec 继承标志，不接管描述符所有权。
    if unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(in crate::server::game_launch) fn publish(session: &Path) -> io::Result<()> {
    let unit = location(session)?.unit();
    let membership = fs::read_to_string("/proc/self/cgroup")?;
    let group = membership.lines().find_map(|line| line.strip_prefix("0::/")).ok_or_else(unavailable)?;
    if Path::new(group).file_name() != Some(unit.as_ref()) {
        return Err(unavailable());
    }
    // 原子且不可覆盖，拒绝以另一进程组的登记解锁输入流。
    let mut pending = tempfile::NamedTempFile::new_in(session)?;
    write!(pending, "/{group}")?;
    pending.persist_noclobber(session.join("cgroup"))?;
    Ok(())
}

// 专用 scope 使用控制组停止语义，避免仅终止兼容层的外层包装器。
fn start(location: &Location) -> io::Result<std::process::Child> {
    Command::new("systemd-run")
        .args([
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--no-ask-password",
            "--property=TimeoutStopSec=2s",
            "--property=KillMode=control-group",
        ])
        .arg(format!("--unit={}", location.unit()))
        .arg("--")
        .arg(env::current_exe()?)
        .args(["game-runtime-worker", "payload"])
        .arg(&location.path)
        .env_remove("SSMT4_GAME_OWNER_FD")
        .stdin(Stdio::piped())
        .spawn()
        .map_err(|_| unavailable())
}

// systemd 拒绝建组或执行器在登记前退出时，绝不能再发送脚本和参数。
fn admit(location: &Location, child: &mut std::process::Child) -> io::Result<()> {
    while location.events()?.is_none() {
        if child.try_wait()?.is_some() {
            return Err(unavailable());
        }
        thread::sleep(Duration::from_millis(20));
    }
    Ok(())
}

pub(in crate::server::game_launch) fn run(session: &Path, input: &Value) -> io::Result<Value> {
    let location = location(session)?;
    let request = serde_json::to_vec(input)?;
    let mut child = start(&location)?;
    let admitted = admit(&location, &mut child);
    // 即使登记失败也须关闭写端并等待子进程，不可使其永久阻塞。
    let sent = child.stdin.take().filter(|_| admitted.is_ok()).map(|mut pipe| pipe.write_all(&request));
    let status = child.wait()?;
    admitted?;
    // 包装器退出后仍可能留有后代。后置脚本与挂载清理必须等整个组退场。
    while location.populated()? {
        thread::sleep(Duration::from_millis(100))
    }
    if session.join("stopping").try_exists()? {
        return Ok(json!({"cleanup":true}));
    }
    let code = status.code().ok_or_else(|| io::Error::other(format!("游戏会话异常退出（{status}）。")))?;
    if code == 0 {
        sent.transpose()?;
    }
    // 退出码 2 已报告实际游戏错误，仍执行清理；其他非零状态发生在启动以前。
    Ok(json!({"cleanup":matches!(code,0|2),"failed":code!=0}))
}
