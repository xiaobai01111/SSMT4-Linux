//! 用真实 user scope 检验独立会话、终止边界和跨助手恢复。

use super::*;
use rustix::{
    event::{PollFd, PollFlags, Timespec, poll},
    process::{Pid, PidfdFlags, pidfd_open},
};
use std::{
    os::fd::OwnedFd,
    time::{Duration, Instant},
};

// 夹具脱离标准流和原会话包装器后仍存活，进程组归属比窗口状态更可靠。
const DETACH: &str = r#"#!/usr/bin/python3
import os, signal, sys, time
from pathlib import Path

name = Path(sys.argv[1])
wrapper = os.getpid()
if os.fork():
    print(f'{name}: detached-wrapper-exit', flush=True)
    os._exit(0)
os.setsid()
os.closerange(0, 3)
signal.signal(signal.SIGTERM, lambda *_: name.with_suffix('.term').touch())
deadline = time.monotonic() + 20
# 先确认包装器已退出，再公布脱离标准流的辅助进程。
while os.getppid() == wrapper:
    if time.monotonic() >= deadline:
        os._exit(43)
    time.sleep(.01)
ready = name.with_suffix('.tmp')
ready.write_text(str(os.getpid()))
ready.replace(name.with_suffix('.pid'))
while not name.with_suffix('.release').exists():
    if time.monotonic() >= deadline:
        name.with_suffix('.expired').touch()
        os._exit(43)
    time.sleep(.02)
os._exit(0)
"#;

const POST: &str =
    "#!/bin/sh\n: > post.ready\nn=0\nuntil [ -e post.release ]; do n=$((n+1)); [ \"$n\" -lt 800 ] || exit 43; sleep .02; done\n";

pub(super) fn wait_for_phase(home: &Path, id: &str, phase: &str) -> io::Result<Value> {
    // 每次都新开助手，避免观察原启动命令中的临时内存状态。
    let deadline = Instant::now() + WAIT;
    loop {
        let state = session(home, id)?;
        if state["phase"] == phase {
            return Ok(state);
        }
        if Instant::now() >= deadline {
            return Err(io::Error::other(format!("{id} 未进入 {phase}：{state}")));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

// 令牌属于会话，而非包装器或其后代；后续测试另行取得真实进程的 pidfd。
fn running_token(home: &Path, id: &str) -> io::Result<String> {
    let state = wait_for_phase(home, id, "running")?;
    let token = state["token"].as_str().expect("运行阶段必须返回令牌");
    assert!(token.len() == 32 && token.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{state}");
    Ok(token.to_owned())
}

fn stop(home: &Path, id: &str, token: &str) -> io::Result<Child> {
    // 请求只提交之前观察到的令牌，不直接操作测试记录中的 PID。
    let mut child = app(home).args(["ui-game-profile", "stop", id]).stdin(Stdio::piped()).spawn()?;
    child.stdin.take().expect("已配置终止请求管道").write_all(token.as_bytes())?;
    Ok(child)
}

fn detached(home: &Path, id: &str) -> Result<(OwnedFd, String), Box<dyn std::error::Error>> {
    // 只有孤儿发布的同步点才记录脱离父进程后的实际隔离组。
    let ready = home.join(format!("{id}.pid"));
    wait_for(&ready)?;
    let raw = fs::read_to_string(ready)?.parse()?;
    let pid = Pid::from_raw(raw).ok_or_else(|| io::Error::other("无效的辅助进程 PID"))?;
    Ok((pidfd_open(pid, PidfdFlags::empty())?, fs::read_to_string(format!("/proc/{raw}/cgroup"))?))
}

fn alive(member: &OwnedFd) -> io::Result<bool> {
    // pidfd 不会因进程号复用而把已终止的夹具误认成存活。
    let mut fds = [PollFd::new(member, PollFlags::IN)];
    Ok(poll(&mut fds, Some(&Timespec { tv_sec: 0, tv_nsec: 0 }))? == 0)
}

fn assert_launch_completed(child: Child) -> TestResult {
    // 回收启动助手后还要核对业务成功；主动停止不等于启动失败。
    let result = child.wait_with_output()?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let body: Value = serde_json::from_slice(&result.stdout)?;
    assert_eq!(body["completed"], true);
    Ok(())
}

#[test]
fn detached_native_session_is_recoverable_and_force_stops_only_its_group() -> TestResult {
    if !supports_user_sessions() {
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (_, db) = storage(home)?;
    // 查询真用户的运行目录时只使用本次夹具独有的游戏 ID。
    let id = format!("detached-{}", uuid::Uuid::new_v4().simple());
    let other = format!("unrelated-{}", uuid::Uuid::new_v4().simple());
    let exe = home.join("detaching-game");
    let post = home.join("post");
    executable(&exe, DETACH)?;
    executable(&post, POST)?;
    save_launch(
        (home, &db),
        &id,
        &json!({"runtime":{"mode":"native"},
        "launch":{"executable":exe,"args":id,"postScript":post,"cwd":home}}),
    )?;
    assert_eq!(session(home, &id)?, json!({"phase":"idle"}));

    let start = || app(home).args(["ui-game-profile", "launch", &id]).spawn();
    // 启动回执必须等整个组，不要在包装器退出时回收 CLI。
    let game = start()?;
    let (member, group) = detached(home, &id)?;
    // 包装器已退出，预期宿主仍发现其后代并拒绝重复启动。
    let token = running_token(home, &id)?;
    assert_launch_busy(app(home).args(["ui-game-profile", "launch", &id]).output()?);

    let other_game = launch((home, &db), &other, &exe)?;
    // 使用同一可执行文件，防止回归到按程序名而不是组身份查杀。
    let (other_member, other_group) = detached(home, &other)?;
    let other_token = running_token(home, &other)?;
    assert_ne!(group, other_group, "两个独立启动不应共用 cgroup");
    let malformed = stop(home, &id, &format!("{token}\n"))?.wait_with_output()?;
    assert!(!malformed.status.success(), "终止请求不接受 token 后的换行");
    assert_eq!(session(home, &id)?, json!({"phase":"running","token":token}));

    // 夹具收到 TERM 后只写标记，并且没有收到自行退出的放行文件。
    let stopped = stop(home, &id, &token)?;
    wait_for(&home.join(format!("{id}.term")))?;
    wait_for(&home.join("post.ready"))?;
    assert!(!alive(&member)?, "后置脚本开始前必须强制清空游戏组");
    assert!(!home.join(format!("{id}.expired")).try_exists()?, "夹具不能以自行超时冒充强制终止");
    assert!(alive(&other_member)?, "不能误杀另一游戏的辅助进程");
    // 同名程序从另一会话启动，不能和目标组一起收到任何信号。
    assert!(!home.join(format!("{other}.term")).try_exists()?);
    assert_eq!(session(home, &other)?, json!({"phase":"running","token":other_token}));
    // 组已经空了，但用户配置的后置步骤尚未完成。
    assert_eq!(session(home, &id)?, json!({"phase":"finishing","token":token}));
    assert_launch_busy(app(home).args(["ui-game-profile", "launch", &id]).output()?);
    fixture_file(&home.join("post.release"), b"")?;
    let reply = stopped.wait_with_output()?;
    assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&reply.stdout)?, json!({"completed":true}));
    assert_launch_completed(game)?;
    assert_eq!(session(home, &id)?, json!({"phase":"idle"}));
    let logs = find_log(home, &format!(r#" "{id}""#))?;
    assert!(logs.contains("INFO [application.stdout] [REDACTED]"), "{logs}");
    assert!(!logs.contains("detached-wrapper-exit"), "{logs}");
    assert!(logs.contains("游戏命令已退出（exitCode=0）"), "{logs}");

    fixture_file(&home.join(format!("{other}.release")), b"")?;
    assert_launch_completed(other_game)?;
    fs::remove_file(home.join(format!("{id}.pid")))?;
    fs::remove_file(home.join(format!("{id}.term")))?;
    let next = start()?;
    // 另一次启动沿用同一个游戏 ID，不沿用已完成会话的令牌。
    let (next_member, _) = detached(home, &id)?;
    let next_token = running_token(home, &id)?;
    assert_ne!(token, next_token);
    let stale = stop(home, &id, &token)?.wait_with_output()?;
    assert!(!stale.status.success(), "旧 token 不能终止同 ID 的新会话");
    assert_eq!(session(home, &id)?, json!({"phase":"running","token":next_token}));
    assert!(alive(&next_member)?);
    assert!(!home.join(format!("{id}.term")).try_exists()?);
    fixture_file(&home.join(format!("{id}.release")), b"")?;
    assert_launch_completed(next)?;
    assert_eq!(session(home, &id)?, json!({"phase":"idle"}));
    Ok(())
}
