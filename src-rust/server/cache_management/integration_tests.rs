//! 用真实下载账本核对盘点与暂停、续传的交界。
//! 应用数据根和目标目录分别创建，只有持久账本能够关联二者。
//! 等写入线程停稳后盘点，避免把正在提交的断点误判为损坏。

use super::{Inventory, Source, Usage};
use crate::server::download::http_fixture::Fixture;
use crate::server::download::{DownloadManager, DownloadSpec, Limits, Phase, TaskId};
use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

type TestResult = Result<(), Box<dyn std::error::Error>>;
const TEST_HOME: &str = "SSMT4_TEST_CACHE_SCAN_HOME";
const FIRST_BLOCK: u64 = 1_048_576;
// 让第一块确认落盘，尾块等待响应头，暂停后服务器才放行。
const SCENARIO: &str = r#"{"/file":[
    {"match":{"Range":"bytes=1048576-1048576"},"size":1048577,"gate_headers":"tail"},
    {"size":1048577,"repeat":true}
]}"#;

#[test]
fn paused_stage_survives_partial_inventory_and_resume() -> TestResult {
    if let Some(home) = env::var_os(TEST_HOME) {
        // 确认本次启动收到配对的路径，避免指向正常运行的数据根。
        assert_eq!(env::var_os("HOME").as_ref(), Some(&home));
        return check_download(&PathBuf::from(home).join(".SSMT4-Linux"));
    }
    // 原生宿主按 HOME 定位生产账本；只给本次测试子进程设置独立位置。
    let isolated = tempfile::tempdir()?;
    let result = Command::new(env::current_exe()?)
        .args(["--exact", "server::cache_management::integration_tests::paused_stage_survives_partial_inventory_and_resume", "--nocapture"])
        .env("HOME", isolated.path())
        .env(TEST_HOME, isolated.path())
        .env_remove(crate::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .output()?;
    assert!(
        result.status.success(),
        "下载盘点子进程失败：{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr),
    );
    Ok(())
}

fn check_download(data: &Path) -> TestResult {
    let mut server = Fixture::new(SCENARIO)?;
    let manager = DownloadManager::with_limits(Limits::default())?;
    // 下载目标使用 HTTP 夹具的目录，与应用数据根分别定位。
    let destination = server.path("");
    let output = destination.join("published");
    let unrelated = destination.join("unrelated");
    fs::File::create_new(&unrelated)?.write_all(b"user data")?;
    let id = manager.submit(DownloadSpec::new(server.url(0, "/file"), &output))?;
    pause_after_first_block(&manager, id, &mut server)?;
    assert!(!output.exists());
    check_paused_inventory(data, &destination, id)?;

    fs::File::create_new(server.path("tail.release"))?;
    manager.resume(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    assert_eq!(fs::metadata(&output)?.len(), FIRST_BLOCK + 1);
    // 扫描前同步的范围只请求过一次，继续时仍使用原始断点。
    let requests = fs::read_to_string(server.path("requests.jsonl"))?;
    assert_eq!(requests.matches("bytes=0-1048575").count(), 1);

    // 发布后仍须读到任务历史，排除成品不能依赖扫描失败。
    let done = Inventory::scan_at(data, |_| {})?;
    assert_eq!(done.issues.len(), 1);
    assert!(done.entries.iter().any(|entry| entry.claim.owner.task == Some(id.0)));
    assert!(done.entries.iter().all(|entry| !entry.path.starts_with(&destination)));
    let untouched = fs::read(unrelated)?;
    assert_eq!(untouched, b"user data");
    manager.shutdown()?;
    Ok(())
}

fn pause_after_first_block(manager: &DownloadManager, id: TaskId, server: &mut Fixture) -> TestResult {
    server.read_when_available("tail.reached")?;
    // 上游开始等待尾块并不代表本机已经提交第一块的断点。
    let deadline = Instant::now() + Duration::from_secs(5);
    while manager.snapshot(id)?.confirmed_bytes != FIRST_BLOCK {
        assert!(Instant::now() < deadline, "首块断点未写入");
        thread::sleep(Duration::from_millis(5));
    }
    manager.pause(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Paused);
    Ok(())
}

fn check_paused_inventory(data: &Path, destination: &Path, id: TaskId) -> TestResult {
    // 旧编号先被枚举，坏账本不能影响之后有效任务的扫描进度。
    assert!(id.0 > 1);
    let broken = data.join("cache/1");
    fs::create_dir(&broken)?;
    fs::File::create_new(broken.join("transfer.json"))?.write_all(b"{")?;
    let mut progress = Vec::new();
    let scan = Inventory::scan_at(data, |processed| progress.push(processed))?;
    assert_eq!(progress, [1, 2]);
    assert_eq!(scan.issues.len(), 1);
    assert!(scan.issues[0].contains("下载任务 1"));

    // 目标旁只应出现账本绑定的暂存数据，普通用户文件不计入盘点。
    let mut beside = scan.entries.iter().filter(|entry| entry.path.starts_with(destination));
    let stage = beside.next().ok_or_else(|| io::Error::other("缺少目标旁的已登记暂存"))?;
    assert!(beside.next().is_none());
    assert!(stage.path.ends_with("data"));
    assert_eq!(stage.path.parent().and_then(Path::parent), Some(destination));
    assert_eq!(stage.claim.owner.source, Source::Download);
    assert_eq!(stage.claim.owner.task, Some(id.0));
    assert_eq!(stage.claim.usage, Usage::InUse);
    // 只有实际分配的正文块才能贡献已占用空间，稀疏占位不计入。
    assert!(stage.stamp.allocated >= FIRST_BLOCK);
    Ok(())
}

// 只有当前测试的子进程获得临时 HOME；父测试和并行用例的全局环境保持独立。
pub(crate) fn in_test_home(name: &str, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    const MARKER: &str = "SSMT4_CACHE_FIXTURE_HOME";
    if let Some(expected) = env::var_os(MARKER) {
        assert_eq!(Some(expected), env::var_os("HOME"));
        crate::server::filesystem::locations::writer_session()?;
        return run();
    }
    let dir = tempfile::tempdir()?;
    let child = Command::new(env::current_exe()?)
        .current_dir(dir.path())
        .args(["--exact", name, "--nocapture"])
        .env("HOME", dir.path())
        .env(MARKER, dir.path())
        // 开发宿主的环境变量优先于 HOME；夹具必须强制走隔离的生产布局。
        .env_remove(crate::RESOURCE_ENV)
        .env_remove("SSMT4_DESKTOP_PORT")
        .output()?;
    // --exact 若拼错名字也会成功退出，因此同时核对确实运行了一项。
    let stdout = String::from_utf8_lossy(&child.stdout);
    if !child.status.success() || !stdout.contains("1 passed") {
        return Err(io::Error::other(format!("隔离测试失败：{stdout} {}", String::from_utf8_lossy(&child.stderr))));
    }
    Ok(())
}
