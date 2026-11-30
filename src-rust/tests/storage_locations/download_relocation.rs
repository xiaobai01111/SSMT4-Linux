//! 用独立下载宿主验证卷迁移，保留旧进程锁与暂停任务的真实磁盘状态。

use super::{http_fixture, plan, reply, seed};
use std::{fs, io, path::Path, process::Command};

/// 不改变并行测试进程的 HOME、当前目录或下载服务单例。
#[test]
fn keeps_download_checkpoints_and_live_service_on_the_original_volume() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    // 只运行宿主用例，避免子进程再创建另一个下载宿主。
    let status = Command::new(std::env::current_exe()?)
        .args(["--exact", "download_relocation::download_target_move_host", "--nocapture"])
        .env("HOME", temp.path())
        .env("XDG_CONFIG_HOME", temp.path().join("xdg"))
        .env("SSMT4_MOVE_FIXTURE", temp.path())
        .current_dir(temp.path())
        .status()?;
    assert!(status.success(), "独立下载宿主退出：{status}");
    Ok(())
}

fn check_service_lock(home: &Path, root: &Path) -> io::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    // 旧进程运行时只持有下载锁，夹具复现这种没有新布局租约的情况。
    let mut options = fs::File::options();
    let create = options.read(true).write(true).create(true).truncate(false);
    let lock = create.mode(0o600).open(root.join("download.lock"))?;
    lock.lock()?;
    let live = reply(home, &["storage-bootstrap"])?;
    assert!(live["error"].as_str().unwrap().contains("下载服务"));
    assert_eq!(live["errorCode"], "STORAGE_DOWNLOAD_SERVICE_BUSY");
    Ok(())
}

/// 只有指定夹具的独立宿主才运行场景，直接运行测试套件时不会重复启动服务。
#[test]
fn download_target_move_host() -> Result<(), Box<dyn std::error::Error>> {
    use ssmt4_linux::download::{DownloadManager, DownloadSpec, Phase};
    let Some(home) = std::env::var_os("SSMT4_MOVE_FIXTURE") else {
        return Ok(());
    };
    let home = Path::new(&home);
    assert_eq!(std::env::current_dir()?, home);
    assert_eq!(std::env::var_os("HOME").as_deref(), Some(home.as_os_str()));
    let root = seed(home)?;
    let data = home.join("新数据");
    fs::create_dir(&data)?;
    plan(home, "data", &data)?;
    check_service_lock(home, &root)?;

    // 在公开 API 返回暂停回执前不允许 HTTP 服务器发回正文，无需猜测派工时序。
    let fx = http_fixture::Fixture::new(r#"{"/body":[{"size":256,"gate_headers":"start","repeat":true}]}"#)?;
    let source = fx.url(0, "/body");
    let paused = DownloadManager::new()?;
    let target = root.join("package");
    let external = home.join("不随数据目录移动");
    let pause = |path: &Path| -> Result<_, Box<dyn std::error::Error>> {
        let id = paused.submit(DownloadSpec::new(source.clone(), path))?;
        paused.pause(id)?;
        assert_eq!(paused.wait(id)?.phase, Phase::Paused);
        Ok(id)
    };
    let moving = pause(&target)?;
    let outside = pause(&external)?;
    // 关闭服务后才尝试迁移，否则只会命中进程锁，测不到持久化任务的阻止条件。
    paused.shutdown()?;
    for _ in 0..2 {
        let blocked = reply(home, &["storage-bootstrap"])?;
        let message = blocked["error"].as_str().expect("未完成下载阻止移动");
        assert!(message.contains("未完成的下载") && message.contains(target.to_str().unwrap()));
        assert_eq!(blocked["errorCode"], "STORAGE_UNFINISHED_DOWNLOAD");
        assert_eq!(blocked["errorParams"]["path"], target.to_str().unwrap());
        assert_eq!(blocked["active"]["data"].as_str(), root.to_str());
        assert!(fs::read_dir(&data)?.next().is_none());
    }

    fs::File::create_new(fx.path("start.release"))?;
    // 新宿主先验证磁盘中的暂停意图，再只继续位于待迁目录下的那份传输。
    // 所有请求共享此门；释放后也只恢复显式选择的任务。
    let resume = DownloadManager::new()?;
    assert_eq!(resume.snapshot(moving)?.phase, Phase::Paused);
    resume.resume(moving)?;
    assert_eq!(resume.wait(moving)?.phase, Phase::Completed);
    assert_eq!(resume.snapshot(outside)?.phase, Phase::Paused);
    resume.shutdown()?;
    // 同一计划此时只剩外部暂停任务；主目录应能迁移，外部目标仍按原身份续传。
    let applied = reply(home, &["storage-bootstrap"])?;
    assert!(applied["error"].is_null());
    let error_code = applied.get("errorCode");
    assert!(error_code.is_none(), "成功的迁移不应返回错误码：{applied}");
    assert_eq!(applied["active"]["data"].as_str(), data.to_str());
    assert_eq!(applied["active"]["logs"].as_str(), root.join("logs").to_str());
    let after = DownloadManager::new()?;
    assert_eq!(after.snapshot(outside)?.phase, Phase::Paused);
    after.resume(outside)?;
    assert_eq!(after.wait(outside)?.phase, Phase::Completed);
    after.shutdown()?;
    let expected: Vec<u8> = (0..256).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    // 两个文件均独立与来源字节比对，避免仅比较彼此时漏掉相同的错误结果。
    for path in [data.join("package"), external] {
        let body = fs::read(&path).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?;
        assert_eq!(body, expected, "{}", path.display());
    }
    Ok(())
}
