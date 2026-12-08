//! 用真实 Linux 信号驱动桌面二进制。夹具提供可观察的窗口卸载、辅助进程和就绪边界。

use super::*;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::process::{Pid, PidfdFlags, Signal, getpgid, pidfd_open, pidfd_send_signal};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::os::{fd::OwnedFd, unix::fs::symlink};
use std::process::{Child, ExitStatus};
use std::time::{Duration, Instant};

// 每个用例独占 HOME、启动目录、数据库和下载锁，可以安全地并发执行。
struct Desktop {
    dir: tempfile::TempDir,
    child: Child,
}

impl Desktop {
    fn start(mode: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path();
        let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/logging/fixtures/shutdown.mjs");
        let bin = path.join("node_modules/nuxt/bin");
        let home = path.join("home");
        fs::create_dir_all(&bin)?;
        seed_worktree(path)?;
        fs::create_dir(&home)?;
        symlink(&fixture, bin.join("nuxt.mjs"))?;
        let terminal = fs::File::create(path.join("stderr"))?;
        // 宿主、下载服务和文件写入者均为正式实现，只替换两个外部程序。
        let child = Command::new(APP)
            .args(["dev", "cargo", "run"])
            .process_group(0)
            .current_dir(path)
            .env("HOME", home)
            .env("SSMT4_ELECTRON", fixture)
            .env("SSMT4_TEST_SHUTDOWN", mode)
            .stderr(terminal)
            .spawn()?;
        Ok(Self { dir, child })
    }

    fn marker(&self, name: &str) -> io::Result<String> {
        let path = self.dir.path().join(name);
        let until = Instant::now() + Duration::from_secs(8);
        // 夹具先安装信号处理再报告 PID，测试不以固定睡眠推测启动完成。
        while Instant::now() < until {
            // 文件刚创建时可能仍为空。仅重试这个窗口和尚未创建的标记。
            let text = match fs::read_to_string(&path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
                result => result?,
            };
            if !text.is_empty() {
                return Ok(text);
            }
            std::thread::sleep(Duration::from_millis(15));
        }
        Err(io::Error::new(io::ErrorKind::TimedOut, format!("夹具未到达 {name}")))
    }

    fn member(&self, name: &str) -> Result<OwnedFd, Box<dyn std::error::Error>> {
        let marker = self.marker(name)?;
        let (inner, namespace) = marker.split_once(' ').ok_or_else(|| io::Error::other("夹具 PID 标记无效"))?;
        // 从本用例的宿主出发，不扫描全局 /proc，也不把命名空间内的 PID 当作宿主 PID。
        for group in process_ids(&children(Pid::from_child(&self.child))?) {
            if let Some(fd) = group_member(group, (inner, namespace))? {
                return Ok(fd);
            }
        }
        Err(io::Error::other(format!("{name} 不属于测试宿主的进程组")).into())
    }

    // 窗口标记在辅助进程写入 PID 后发布；先等它可避免向未就绪进程发信号。
    fn window_and_worker(&self) -> Result<(OwnedFd, OwnedFd), Box<dyn std::error::Error>> {
        Ok((self.member("window-ready")?, self.member("worker-pid")?))
    }

    fn interrupt(&self, signal: Signal) -> io::Result<()> {
        // 模拟进程管理器单独通知宿主。组外的 Electron 和 Nuxt 要等宿主协调退出。
        rustix::process::kill_process(Pid::from_child(&self.child), signal)?;
        Ok(())
    }

    fn finish(&mut self) -> Result<(ExitStatus, String), Box<dyn std::error::Error>> {
        // 测试超时覆盖正常宽限期及最后的孤儿回收，能暴露阻塞在 IPC 的死锁。
        let deadline = Instant::now() + Duration::from_secs(13);
        let status = loop {
            if let Some(status) = self.child.try_wait()? {
                break status;
            }
            if Instant::now() >= deadline {
                return Err(io::Error::other("宿主退出超时").into());
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        let project = self.dir.path();
        let path = session_path(project)?;
        // 退出路径须交还写入锁和下载服务锁，下一次启动才能立即接管。
        assert_unlocked(&path)?;
        assert_unlocked(&project.join(".SSMT4-Linux/download.lock"))?;
        let bytes = fs::read(path)?;
        // 检查整段输出也能发现进程绕过日志器写出的退出错误。
        let terminal = fs::read(project.join("stderr"))?;
        Ok((status, shutdown_records(status, bytes, &terminal)?))
    }
}

fn group_member(group: Pid, marker: (&str, &str)) -> io::Result<Option<OwnedFd>> {
    let mut pending = vec![group];
    while let Some(pid) = pending.pop() {
        // 先固定进程身份，再核对进程组及命名空间中的实际身份。
        let Ok(fd) = pidfd_open(pid, PidfdFlags::empty()) else { continue };
        if getpgid(Some(pid)) != Ok(group) {
            continue;
        }
        if matches_marker(pid, marker) {
            return Ok(Some(fd));
        }
        pending.extend(process_ids(&children(pid)?));
    }
    Ok(None)
}

fn matches_marker(pid: Pid, (inner, namespace): (&str, &str)) -> bool {
    let path = format!("/proc/{}", pid.as_raw_pid());
    let same_namespace = fs::read_link(format!("{path}/ns/pid")).is_ok_and(|link| link.as_os_str() == namespace);
    // 最后一个 NSpid 属于夹具所看到的命名空间；不比较外层的数字 PID。
    same_namespace
        && fs::read_to_string(format!("{path}/status")).is_ok_and(|status| {
            status.lines().find_map(|line| line.strip_prefix("NSpid:")).and_then(|ids| ids.split_whitespace().last()) == Some(inner)
        })
}

fn children(parent: Pid) -> io::Result<String> {
    let pid = parent.as_raw_pid();
    match fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(String::new()),
        result => result,
    }
}

fn process_ids(children: &str) -> impl Iterator<Item = Pid> + '_ {
    children.split_whitespace().filter_map(|raw| {
        let pid = raw.parse().ok()?;
        Pid::from_raw(pid)
    })
}

fn shutdown_records(status: ExitStatus, disk: Vec<u8>, terminal: &[u8]) -> io::Result<String> {
    if status.signal() != Some(libc::SIGKILL) {
        return paired_records(disk, terminal);
    }
    // SIGKILL 不执行刷盘屏障；两端已交付的共同前缀仍不能改写或错序。
    let common = disk.len().min(terminal.len());
    assert!(disk[..common].contains(&b'\n'), "强制终止前应至少交付一条启动记录");
    assert_eq!(disk[..common], terminal[..common]);
    let longest = if disk.len() >= terminal.len() { &disk } else { terminal };
    // 任一设备可能在写半行时被杀；只检查最后一条完整记录之前的内容。
    let end = longest.iter().rposition(|&byte| byte == b'\n').unwrap() + 1;
    let completed = std::str::from_utf8(&longest[..end]).map_err(io::Error::other)?;
    Ok(completed.to_owned())
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // 测试本身断言失败时也回收私有宿主，让内核通知其子进程。
        if self.child.try_wait().is_ok_and(|status| status.is_none()) {
            let _killed = self.child.kill();
            let _reaped = self.child.wait();
        }
    }
}

fn stopped(member: &OwnedFd, name: &str) -> TestResult {
    // 进程结束后 pidfd 可读，无需解析 ps 输出或根据名字查杀进程。
    let mut fds = [PollFd::new(member, PollFlags::IN)];
    let grace = Timespec { tv_sec: 5, tv_nsec: 0 };
    assert_eq!(poll(&mut fds, Some(&grace))?, 1, "{name} 仍在运行");
    Ok(())
}

#[test]
fn signals_unload_window_before_stopping_server_and_draining_logs() -> TestResult {
    // 三种信号都要保留首次原因；重复通知不能打断窗口卸载与最后一条日志回执。
    for (signal, name) in [(Signal::INT, "SIGINT"), (Signal::TERM, "SIGTERM"), (Signal::HUP, "SIGHUP")] {
        let mut app = Desktop::start("normal")?;
        let (window, worker) = app.window_and_worker()?;
        app.interrupt(signal)?;
        app.interrupt(signal)?;
        let (status, events) = app.finish()?;
        assert!(status.success());
        stopped(&window, "窗口")?;
        stopped(&worker, "窗口辅助进程")?;
        // 同时核对服务关闭顺序及子进程没有被宿主提前广播信号。
        assert_eq!(app.marker("server-alive-at-unload")?, "true");
        assert!(app.dir.path().join("window-shutdown-requested").exists());
        assert!(!app.dir.path().join("window-signalled").exists());
        assert!(!app.dir.path().join("worker-signalled").exists());
        assert!(events.contains("WARNING [frontend] 页面完成卸载"));
        assert!(!events.contains(" ERROR "));
        assert!(events.contains(&format!("INFO [core.launcher] 应用会话已关闭（{name}）")));
    }
    Ok(())
}

#[test]
fn terminal_interrupt_only_reaches_the_host_foreground_group() -> TestResult {
    let mut app = Desktop::start("normal")?;
    app.marker("window-ready")?;
    // 模拟终端驱动把 Ctrl+C 发给整个前台进程组；该组长是本测试独占的宿主。
    rustix::process::kill_process_group(Pid::from_child(&app.child), Signal::INT)?;
    let (status, events) = app.finish()?;
    assert!(status.success(), "{events:?}");
    assert!(events.contains("WARNING [frontend] 页面完成卸载"));
    assert!(events.contains("INFO [core.launcher] 应用会话已关闭（SIGINT）"));
    Ok(())
}

#[test]
fn interrupt_before_port_or_log_handshake_closes_cleanly() -> TestResult {
    // 两个启动边界分别覆盖尚无窗口和已建管道但还没读取握手。
    for (mode, ready) in [("before-port", "server-pid"), ("before-hello", "window-ready")] {
        let mut app = Desktop::start(mode)?;
        app.marker(ready)?;
        app.interrupt(Signal::INT)?;
        let (status, events) = app.finish()?;
        assert!(status.success(), "{events:?}");
        assert!(events.contains("INFO [core.launcher] 应用会话已关闭"));
        assert_eq!(app.dir.path().join("window-ready").exists(), mode == "before-hello");
        assert_eq!(app.dir.path().join("window-shutdown-requested").exists(), mode == "before-hello");
    }
    Ok(())
}

#[test]
fn browser_crash_reaps_orphaned_worker_and_preserves_failure() -> TestResult {
    let mut app = Desktop::start("normal")?;
    let (window, worker) = app.window_and_worker()?;
    // 辅助进程忽略 TERM，组长突然死亡后宿主仍须清理这个孤儿。
    pidfd_send_signal(&window, Signal::KILL)?;
    let (status, events) = app.finish()?;
    stopped(&worker, "窗口辅助进程")?;
    // 保留组长的真实退出信号，后续孤儿回收不能覆盖最先发生的错误。
    assert_eq!(status.code(), Some(1));
    assert!(
        events
            .lines()
            .any(|line| line.contains("ERROR [core.launcher]") && (line.contains("SIGKILL") || line.contains("exit status: 137"))),
        "{events}"
    );
    Ok(())
}

#[test]
fn losing_the_dev_server_closes_the_window_and_keeps_the_crash_reason() -> TestResult {
    let mut app = Desktop::start("normal")?;
    // 即使故障发生在另一个进程组，窗口和其辅助进程也要退出。
    let (window, worker) = app.window_and_worker()?;
    let server = app.member("server-pid")?;
    // 运行中的窗口失去 Nuxt 时，应排空窗口日志并保留最初的开发服务器故障。
    pidfd_send_signal(&server, Signal::KILL)?;
    let (status, events) = app.finish()?;
    stopped(&window, "窗口")?;
    stopped(&worker, "窗口辅助进程")?;
    assert_eq!(status.code(), Some(1));
    // 窗口仍有机会交付卸载事件，最终错误应能准确定位到 Nuxt。
    assert!(events.contains("WARNING [frontend] 页面完成卸载"));
    assert!(
        events.lines().any(|line| line.contains("ERROR [core.launcher]") && line.contains("Nuxt") && line.contains("SIGKILL")),
        "{events}"
    );
    Ok(())
}

#[test]
fn stalled_window_is_force_reaped_and_reported_as_failure() -> TestResult {
    let mut app = Desktop::start("normal")?;
    let (window, worker) = app.window_and_worker()?;
    // 暂停整个主进程，确保它不可能在宽限期内消费关闭请求。
    pidfd_send_signal(&window, Signal::STOP)?;
    app.interrupt(Signal::TERM)?;
    let (status, events) = app.finish()?;
    stopped(&worker, "窗口辅助进程")?;
    assert!(!status.success());
    assert!(events.lines().any(|line| line.contains("ERROR [core.launcher]") && line.contains("未响应退出请求")));
    Ok(())
}

#[test]
fn kernel_notifies_both_leaders_when_host_is_killed() -> TestResult {
    // 宿主无法运行析构；启动时注册的父进程死亡信号仍需通知两个直接子进程。
    let mut app = Desktop::start("normal")?;
    let (window, worker) = app.window_and_worker()?;
    let server = app.member("server-pid")?;
    app.interrupt(Signal::KILL)?;
    let (status, events) = app.finish()?;
    for (name, child) in [("Nuxt", server), ("窗口", window), ("窗口辅助进程", worker)] {
        // 即使宿主没有机会调用 wait，真实子进程也必须结束运行。
        stopped(&child, name)?;
    }
    assert_eq!(status.signal(), Some(libc::SIGKILL));
    assert!(!events.contains("应用会话已关闭"));
    Ok(())
}
