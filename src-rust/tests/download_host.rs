//! 从独立进程启动公共服务；杀掉持锁进程后，另一宿主复核任务缓存回执与目标卷。

#[path = "../server/download/http_fixture.rs"]
mod http_fixture;
use http_fixture::Fixture;
use ssmt4_linux::download::*;
use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, io};

const ROUTES: &str = r#"{"/crash":[
    {"match":{"Range":"bytes=1048576-2097151"},"size":2097153,"gate_headers":"middle"},
    {"match":{"Range":"bytes=2097152-2097152"},"size":2097153,"gate_headers":"tail"},
    {"size":2097153,"repeat":true}]}"#;
type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 测试断言提前返回时也必须停止宿主子进程。
struct Host(Child);
impl Drop for Host {
    fn drop(&mut self) {
        let _exited = self.0.kill();
        let _reaped = self.0.wait();
    }
}

fn launch(fx: &Fixture, mode: &str) -> io::Result<Host> {
    // 启动 Cargo 生成的同一测试二进制，只运行宿主入口。
    let executable = env::current_exe()?;
    let child = Command::new(executable)
        .args(["--exact", "public_host_entry", "--nocapture"])
        .env("HOME", fx.path("home"))
        .env_remove("SSMT4_WORKTREE_RESOURCES")
        .env("XDG_CONFIG_HOME", fx.path("legacy"))
        .env("SSMT4_TEST_DOWNLOAD_PHASE", mode)
        .env("SSMT4_TEST_DOWNLOAD_SOURCE", fx.url(0, "/crash"))
        .current_dir(fx.path(""))
        .stdin(Stdio::piped())
        .spawn()?;
    Ok(Host(child))
}

/// 运行在具备独立 HOME 的宿主进程。父进程只通过文件屏障观察真实状态。
#[test]
fn public_host_entry() -> TestResult {
    let Ok(mode) = env::var("SSMT4_TEST_DOWNLOAD_PHASE") else {
        return Ok(());
    };
    // 另一个宿主活着时，真实用户目录只允许一个调度器。
    if mode == "contended" {
        let opened = DownloadManager::new();
        assert!(matches!(opened,Err(DownloadError::Io(e)) if e.kind()==io::ErrorKind::WouldBlock));
        return Ok(());
    }
    if mode == "attest" {
        return Ok(DownloadManager::new()?.shutdown()?);
    }
    if mode == "wrong-root" {
        let Err(DownloadError::Io(error)) = DownloadManager::new() else {
            panic!("同名替代根未被识别");
        };
        assert_eq!(ssmt4_linux::UiIssue::from_io(&error).map(|issue| issue.code), Some("STORAGE_VOLUME_CHANGED"));
        return Ok(());
    }
    // 后来启动的 Rust 宿主可通过常驻服务入口读取持久终态。
    if mode == "history" {
        let id = previous_id()?;
        let saved = ssmt4_linux::with_download_service(|service| service.snapshot(id))??;
        assert_eq!(saved.phase, Phase::Completed);
        return Ok(());
    }
    drive_host(&mode)
}

/// 运行期动作均调用正常 Rust API，测试入口只负责路由子进程角色。
fn drive_host(mode: &str) -> TestResult {
    let manager = DownloadManager::new()?;
    match mode {
        "run" | "pause" | "shutdown" => start_writer(&manager, mode)?,
        // 暂停意图须先恢复成 Paused，收到用户继续才允许网络派工。
        "resume" => {
            let id = previous_id()?;
            let snapshot = manager.snapshot(id)?;
            assert_eq!((snapshot.phase, snapshot.confirmed_bytes), (Phase::Paused, 1048576));
            manager.resume(id)?;
            assert_eq!(manager.wait(id)?.phase, Phase::Completed);
        }
        "reopen" => assert_eq!(manager.wait(previous_id()?)?.phase, Phase::Completed),
        _ => unreachable!("未知测试宿主动作"),
    }
    manager.shutdown()?;
    Ok(())
}

// ID 来自上一宿主的真实提交回执，与进程内存中的任务队列无关。
fn previous_id() -> Result<TaskId, Box<dyn std::error::Error>> {
    let saved = fs::read_to_string("task-id")?;
    let id = saved.parse()?;
    Ok(TaskId(id))
}

fn start_writer(manager: &DownloadManager, mode: &str) -> TestResult {
    let source = env::var("SSMT4_TEST_DOWNLOAD_SOURCE")?;
    let destination = env::current_dir()?.join("published");
    let id = manager.submit(DownloadSpec::new(source, destination))?;
    let deadline = Instant::now() + Duration::from_secs(8);
    while manager.snapshot(id)?.confirmed_bytes != 1048576 {
        assert!(Instant::now() < deadline, "从公共服务等待首块持久回执超时");
        std::thread::sleep(Duration::from_millis(10));
    }
    // Run 和 Pause 两份持久意图应在重启时分别生效。
    if mode == "pause" {
        manager.pause(id)?;
        assert_eq!(manager.wait(id)?.phase, Phase::Paused);
    }
    if mode == "shutdown" {
        manager.shutdown()?;
        assert!(matches!(
            manager.submit(DownloadSpec::new("http://127.0.0.1/", env::current_dir()?.join("late"))),
            Err(DownloadError::Closed)
        ));
    }
    // 屏障晚于回执和任务 ID 文件，父进程能够准确选择故障窗口。
    let persisted = fs::write("task-id", id.0.to_string());
    persisted?;
    fs::File::create_new("host-ready")?;
    // 等待父进程发送 SIGKILL，不主动运行析构或正常关闭路径。
    if mode == "shutdown" {
        return Ok(());
    }
    let mut command = Vec::new();
    io::stdin().read_to_end(&mut command)?;
    Ok(())
}

fn crash_at_checkpoint(mode: &str) -> TestResult {
    let mut fx = Fixture::new(ROUTES)?;
    fs::create_dir(fx.path("home"))?;
    // 最终文件放在临时 HOME 之外，验证调用方目标与服务数据根相互独立。
    let mut writer = launch(&fx, mode)?;
    fx.read_when_available("host-ready")?;
    if mode == "run" {
        // 两条请求实际到达 HTTP 服务器后再强杀，保证确有未回执的派工。
        fx.read_when_available("middle.reached")?;
        fx.read_when_available("tail.reached")?;
    }
    terminate_writer(&fx, &mut writer, mode)?;
    verify_recovered(&fx, mode)
}

/// 正常退出和强制终止都由独立父进程检查退出状态。
fn terminate_writer(fx: &Fixture, writer: &mut Host, mode: &str) -> TestResult {
    if mode == "shutdown" {
        assert!(writer.0.wait()?.success());
    } else {
        let mut contender = launch(fx, "contended")?;
        assert!(contender.0.wait()?.success());
        // 强制终止不运行析构，也不能提交额外的关闭检查点。
        writer.0.kill()?;
        assert!(!writer.0.wait()?.success());
    }
    Ok(())
}

/// 重启和再次查询终态分别运行在新的进程，便于识别重复请求。
fn verify_recovered(fx: &Fixture, mode: &str) -> TestResult {
    for name in ["middle.release", "tail.release"] {
        fs::File::create_new(fx.path(name))?;
    }
    let restart = if mode == "pause" { "resume" } else { "reopen" };
    let mut recovered = launch(fx, restart)?;
    assert!(recovered.0.wait()?.success());
    // 再开一次检查终态不会产生新的网络请求。
    let before = fs::read_to_string(fx.path("requests.jsonl"))?;
    let mut history = launch(fx, "history")?;
    assert!(history.0.wait()?.success());
    let after = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert_eq!(before.lines().filter(|s| s.contains("\"request\"")).count(), after.lines().filter(|s| s.contains("\"request\"")).count());
    assert_eq!(after.matches("bytes=0-1048575").count(), 1);
    assert_eq!(after.matches("\"bytes=0-0\"").count(), 1);
    // 日志核对请求区间之后，再独立验证整个结果文件。
    let data = fs::read(fx.path("published"))?;
    assert_eq!(data.len(), 2097153);
    assert!(data.iter().enumerate().all(|(i, b)| *b == ((i * 31 + 7) % 251) as u8));
    assert_durable_attempts(fx, mode)?;
    Ok(())
}

/// 正常排空不消耗重启重发预算，强杀时已经发出的两条范围需要新的许可。
fn assert_durable_attempts(fx: &Fixture, mode: &str) -> TestResult {
    let id: i64 = fs::read_to_string(fx.path("task-id"))?.parse()?;
    let dir = fx.path("home/.SSMT4-Linux/cache").join(id.to_string());
    let record = |name: &str| -> io::Result<serde_json::Value> {
        let path = dir.join(name);
        let file = fs::File::open(&path).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?;
        serde_json::from_reader(file).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{}：{e}", path.display())))
    };
    let transfer = record("transfer.json")?;
    assert_eq!(transfer["key"]["task"], id);
    assert_eq!(transfer["phase"], "completed");
    // 完成的范围正文已有非零代号；不能拿初始预算或旧代回执冒充当前代。
    let generation = transfer["key"]["number"].as_i64().expect("正文代号");
    assert!(generation > 0);
    let retry = record(&format!("retry-{generation}.json"))?;
    assert_eq!(retry["key"], transfer["key"]);
    let used = retry["state"]["used"].as_u64().expect("已消耗预算");
    let expected = if mode == "run" { 2 } else { 0 };
    assert_eq!(used, expected);
    Ok(())
}

#[test]
fn running_host_recovers_only_missing_ranges_after_sigkill() -> TestResult {
    crash_at_checkpoint("run")
}

#[test]
fn paused_host_preserves_intent_after_sigkill_and_reacquires_service_lock() -> TestResult {
    crash_at_checkpoint("pause")
}

#[test]
fn ordered_shutdown_preserves_running_intent_and_releases_the_store() -> TestResult {
    crash_at_checkpoint("shutdown")
}

#[test]
fn replaced_download_roots_leave_no_locks_cache_or_settings_migration() -> TestResult {
    for role in ["data", "config"] {
        let fx = Fixture::new("{}")?;
        let home = fx.path("home");
        fs::create_dir(&home)?;
        let command = || {
            let mut command = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
            command
                .env("HOME", &home)
                .env("XDG_CONFIG_HOME", fx.path("legacy"))
                .env_remove("SSMT4_WORKTREE_RESOURCES")
                .env_remove("SSMT4_DESKTOP_PORT")
                .current_dir(fx.path(""));
            command
        };
        let storage = |args: &[&str]| -> TestResult {
            let output = command().args(args).output()?;
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
            Ok(())
        };
        let selected = fx.path("selected");
        fs::create_dir(&selected)?;
        storage(&["ui-storage", "set", role, selected.to_str().unwrap()])?;
        storage(&["storage-bootstrap"])?;
        assert!(launch(&fx, "attest")?.0.wait()?.success());
        let parked = fx.path("original");
        let moved = fs::rename(&selected, &parked);
        moved?;
        fs::create_dir(&selected)?;
        let old_settings = b"version=1\nlocale=fr\n";
        let config = if role == "data" { selected.join("config") } else { selected.clone() };
        fs::create_dir_all(&config)?;
        // 替换卷中的旧设置是负对照，拒绝时不能顺手做配置迁移。
        let written = fs::write(config.join("global.conf"), old_settings);
        written?;
        assert!(launch(&fx, "wrong-root")?.0.wait()?.success());
        let denied = command()
            .arg("download-center-host")
            .env("SSMT4_NATIVE_LOG_PIPE", fx.path("unused-log-pipe"))
            .env("SSMT4_OPERATION_ID", "00000000-0000-0000-0000-000000000007")
            .output()?;
        assert!(!denied.status.success() && denied.stdout.is_empty());
        let errors = String::from_utf8_lossy(&denied.stderr);
        assert!(
            errors
                .lines()
                .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
                .any(|event| event["kind"] == "businessError" && event["errorCode"] == "STORAGE_VOLUME_CHANGED"),
            "{errors}"
        );
        assert!(!selected.join("download.lock").exists());
        assert!(!selected.join("cache").exists());
        let retained = fs::read(config.join("global.conf"))?;
        assert_eq!(retained, old_settings);
        assert_eq!(fs::read_dir(config)?.count(), 1);
        fs::remove_dir_all(&selected)?;
        let restored = fs::rename(parked, selected);
        restored?;
        assert!(launch(&fx, "attest")?.0.wait()?.success());
    }
    Ok(())
}

// 三类真实组件安装分别停在解包和发布边界验证盘点，最后复验自动回收。
#[test]
fn cache_inventory_protects_components_through_publication() -> TestResult {
    cache_fixture("cache.component_scan")
}

// 两次快照之间修改临时文件和链接，验证统计、续页和权限隔离。
#[test]
fn cache_inventory_counts_allocated_space_and_stable_pages() -> TestResult {
    cache_fixture("cache.space_scan")
}

// 安全清理要在身份变化时跳过替代物，同时删除同批次未改变的已释放文件。
#[test]
fn cache_safe_cleanup_retains_same_name_replacement_and_refreshes() -> TestResult {
    cache_fixture("cache.safe_clean")
}

// 真实宿主执行手动预览和确认，过期选择与换入的同名候选须分别受保护。
#[test]
fn cache_manual_preview_confirms_only_the_selected_released_files() -> TestResult {
    cache_fixture("cache.manual_clean")
}

// 两个独立的游戏父任务生成可释放分卷并触发宿主后台清理，比较开关两侧。
#[test]
fn cache_auto_cleanup_follows_real_game_settlement_and_policy() -> TestResult {
    cache_fixture("cache.auto_clean")
}

// 两个启动开关、业务锁和迁移屏障都经过生产宿主，随后才允许启动清理。
#[test]
fn cache_startup_cleanup_waits_for_locks_and_stable_storage() -> TestResult {
    cache_fixture("cache.startup_clean")
}

// 在真实解绑前终止宿主，以跨进程身份和日志核对安全恢复及重复执行。
#[test]
fn cache_cleanup_reopens_interrupted_quarantine_safely() -> TestResult {
    cache_fixture("cache.cleanup_restart")
}

fn cache_fixture(name: &str) -> TestResult {
    let status = Command::new("python3")
        .arg("-B")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures"))
        .args([name, env!("CARGO_BIN_EXE_ssmt4-linux")])
        .status()?;
    assert!(status.success(), "缓存场景 {name} 失败：{status}");
    Ok(())
}
