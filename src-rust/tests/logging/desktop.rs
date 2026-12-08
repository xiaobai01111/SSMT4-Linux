//! 真实 Rust 桌面宿主与运行生产 JS 通道的子进程共享一次日志会话。

use super::*;

#[test]
fn desktop_child_and_download_host_write_one_session_until_shutdown() -> TestResult {
    // 即使启动者继承了开发窗口的环境，静态桌面仍只使用本次测试的 HOME。
    let home = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let resources = project.path().join("resource");
    fs::create_dir(&resources)?;
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let electron = root.join("src-rust/tests/logging/fixtures/electron");
    // 安装态的 Electron 不由 PATH 寻找，下载服务和 fd 0 的 socket 仍走生产路径。
    let output = Command::new(APP)
        .arg("desktop")
        .current_dir(project.path())
        .env("HOME", home.path())
        .env("SSMT4_ELECTRON", electron)
        .env("SSMT4_INSTALLED_LAUNCHER", root.join("launch"))
        .env("SSMT4_TEST_STORAGE_MODE", "production")
        .env("SSMT4_DESKTOP_PORT", "3100")
        .env(ssmt4_linux::RESOURCE_ENV, resources)
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let records = saved_session(home.path(), &output)?;
    assert!(home.path().join(".SSMT4-Linux/Metadata/index.sqlite3").is_file());
    assert!(home.path().join(".SSMT4-Linux/locations/metadata-v1").is_file());
    for path in [".SSMT4-Linux", ".ssmt4-linux-locations"] {
        assert!(!project.path().join(path).try_exists()?);
    }
    // 窗口告警与 Rust 下载服务写在同一文件；生产入口不放行调试记录。
    assert!(records.contains("WARNING [frontend] 已重新载入视图：[REDACTED]"), "{records}");
    assert!(records.contains("INFO [core"));
    assert!(!records.contains(" DEBUG "));
    // 凭据告警不应抹去同级、不含凭据的独立诊断。
    let renderer: Vec<_> = records.lines().filter(|line| line.contains("WARNING [frontend.render]")).collect();
    assert_eq!(renderer.len(), 2, "{records}");
    assert!(renderer.iter().any(|line| line.ends_with("src/First.vue: fetch failed")), "{records}");
    assert!(renderer.iter().any(|line| line.ends_with("[REDACTED]")), "{records}");
    for private in ["private-value", "fixture-render"] {
        assert!(!records.contains(private), "{records}");
    }
    Ok(())
}

// 轻量包以静态桌面启动，不提供包内 Electron 或其他覆盖项。
#[test]
fn lightweight_desktop_runs_versioned_system_electron() -> TestResult {
    let home = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let mut command = Command::new(APP);
    use_versioned_electron(&mut command, project.path(), "electron44")?;
    let output = command
        .arg("desktop")
        .env("HOME", home.path())
        .env("SSMT4_TEST_STORAGE_MODE", "production")
        .env("SSMT4_TEST_NO_VIEW", "1")
        .current_dir(project.path())
        .output()?;
    assert!(output.status.success(), "{output:?}");
    let records = saved_session(home.path(), &output)?;
    assert!(records.contains("WARNING [frontend] 已重新载入视图"), "{records}");
    Ok(())
}

#[test]
fn contended_download_lock_reports_the_cause_before_starting_a_degraded_window() -> TestResult {
    use std::os::unix::fs::OpenOptionsExt;

    let home = tempfile::tempdir()?;
    let data = home.path().join(".SSMT4-Linux");
    // 未登记目录中的同名文件不能证明下载争用；先建立正式的测试布局。
    let setup = Command::new(APP).env("HOME", home.path()).arg("storage-bootstrap").output()?;
    assert!(setup.status.success(), "{setup:?}");
    // 与另一个实例相同的内核锁，只持有本测试私有的 inode。
    let lock = fs::File::options().write(true).create(true).truncate(false).mode(0o600).open(data.join("download.lock"))?;
    lock.lock()?;
    // 同一夹具仍运行真实日志通道，但不能获得被其他实例持有的下载套接字。
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let output = Command::new(APP)
        .arg("desktop")
        .env("HOME", home.path())
        .current_dir(home.path())
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env("SSMT4_ELECTRON", root.join("src-rust/tests/logging/fixtures/electron"))
        .env("SSMT4_INSTALLED_LAUNCHER", root.join("launch"))
        .env("SSMT4_TEST_DOWNLOAD_UNAVAILABLE", "1")
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let summary = "WARNING [core.download] 原生下载服务不可用：下载服务正被另一个实例使用，请先退出该实例";
    let cause = io::Error::from_raw_os_error(libc::EWOULDBLOCK);
    // 启动诊断与实际子进程回执有先后关系，文件和终端都应包含同一个因果链。
    let records = saved_session(home.path(), &output)?;
    let lock_warning = records.lines().position(|line| line.ends_with(&format!(r"{summary}\n{cause}")));
    let window = records.lines().position(|line| line.contains("WARNING [frontend] 已重新载入视图"));
    assert!(matches!((lock_warning, window), (Some(before), Some(after)) if before < after), "{records}");
    Ok(())
}
