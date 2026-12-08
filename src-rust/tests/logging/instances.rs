//! 并行写者独占各自文件；强杀和 panic 不会改写其他日志。

use super::*;
use std::{
    io::{BufRead, BufReader},
    process::Child,
};

// 将当前宿主停在下一次读帧前，持锁状态由真实内核决定。
fn start_active(home: &Path) -> io::Result<(Child, String)> {
    let mut child = quiet_writer(home).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn()?;
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    // 握手成功再喂入事件，使父进程知道写入者已创建文件。
    let mut hello = String::new();
    stdout.read_line(&mut hello)?;
    let item = entry("ERROR", "crashed_session");
    writeln!(child.stdin.as_mut().unwrap(), "{item}")?;
    let mut reply = String::new();
    stdout.read_line(&mut reply)?;
    assert_eq!(reply, "ok\n");
    // 事件 ACK 是入队回执；强杀前须显式完成写入屏障。
    writeln!(child.stdin.as_mut().unwrap(), "{}", json!({"v":2,"action":"flush","args":{}}))?;
    reply.clear();
    stdout.read_line(&mut reply)?;
    assert_eq!(serde_json::from_str::<Value>(&reply)?["ok"], true);
    let handshake: Value = serde_json::from_str(&hello)?;
    Ok((child, handshake["sessionId"].as_str().unwrap().to_owned()))
}

fn quiet_writer(home: &Path) -> Command {
    let mut writer = command(home);
    writer.stderr(Stdio::null());
    writer
}

// 全部启动以后再逐一等待，让重叠会话真实竞争同一天的文件名。
fn concurrent(home: &Path, count: usize) -> io::Result<()> {
    let mut command = quiet_writer(home);
    command.stdin(Stdio::null()).stdout(Stdio::null());
    let workers = (0..count).map(|_| command.spawn()).collect::<io::Result<Vec<_>>>()?;
    for mut worker in workers {
        assert!(worker.wait()?.success());
    }
    Ok(())
}

#[test]
fn removed_history_helper_is_rejected() -> TestResult {
    let home = tempfile::tempdir()?;
    // 已下线的原生助手必须通过通用拒绝路径退出，不能返回历史 JSON。
    let output = Command::new(APP).arg("ui-log-history").env("HOME", home.path()).output()?;
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert!(String::from_utf8_lossy(&output.stderr).contains("未知桌面助手命令"));
    Ok(())
}

#[test]
fn concurrent_sessions_protect_live_log_after_sigkill() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (mut active, id) = start_active(home)?;
    concurrent(home, 10)?;
    let paths = session_parts(home)?;
    // 默认最多保留十个文本卷，其他写者可打包已关闭的卷，但不能归档活动文件。
    assert!(paths.len() <= 10, "并发写入不应突破文本卷数量上限");
    let suffix = format!("-[{id}].log");
    let path =
        paths.iter().find(|path| path.file_name().is_some_and(|name| name.to_string_lossy().ends_with(&suffix))).expect("活动日志文件仍在");
    let file = fs::File::open(path)?;
    assert!(matches!(file.try_lock(), Err(fs::TryLockError::WouldBlock)));
    active.kill()?;
    assert!(!active.wait()?.success());
    // 强杀不执行关闭逻辑，内核会释放锁，已确认落盘的记录仍在。
    file.try_lock().map_err(io::Error::other)?;
    let saved = fs::read_to_string(path)?;
    assert!(saved.contains("ERROR [frontend] crashed_session"));
    Ok(())
}

#[test]
fn rust_unwind_uses_the_existing_global_file() -> TestResult {
    const CHILD: &str = "SSMT4_TEST_PANIC_LOG";
    if std::env::var_os(CHILD).is_some() {
        return panic_child();
    }
    let home = tempfile::tempdir()?;
    let result = Command::new(std::env::current_exe()?)
        .args(["--exact", "instances::rust_unwind_uses_the_existing_global_file"])
        // 独立 HOME 既隔离历史，也让父进程能在异常退出后检查留盘内容。
        .env("HOME", home.path())
        .env(CHILD, "1")
        .output()?;
    assert!(!result.status.success());
    let logs = fs::read_to_string(session_path(home.path())?)?;
    assert!(logs.contains("刚完成读取配置"));
    assert!(logs.contains("ERROR [core.panic] Rust 线程发生 panic：[REDACTED]"));
    assert!(!logs.contains("fixture-panic"));
    assert!(!logs.contains("panicked at"));
    Ok(())
}

fn panic_child() -> TestResult {
    use ssmt4_linux::logging::{Event, Level, Logger, Policy};
    let _layout = ssmt4_linux::storage_session(false)?;
    let logger = Logger::for_user(Policy::default()).share();
    logger.rust(Event::new(Level::Info, ("launcher", "before_panic"), "刚完成读取配置"))?;
    logger.flush(std::time::Duration::from_secs(2))?;
    // 正常展开让全局 Logger 排空，不另写报告或输出原始 panic 内容。
    panic!("password=fixture-panic");
}
