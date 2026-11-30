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
    assert!(records.contains("WARNING [frontend] 已重新载入视图：Cookie: private-value"));
    assert!(records.contains("INFO [core"));
    assert!(!records.contains(" DEBUG "));
    // 两条同等级控制台警告不能因包含路径或凭据而失去区别。
    for message in ["src/First.vue: fetch failed", "https://example.test/view?token=fixture-render"] {
        assert!(records.lines().any(|line| line.ends_with(&format!("WARNING [frontend.render] {message}"))), "{records}");
    }
    Ok(())
}

#[test]
fn contended_download_lock_reports_the_cause_before_starting_a_window() -> TestResult {
    use std::os::unix::fs::OpenOptionsExt;

    let home = tempfile::tempdir()?;
    let data = home.path().join(".SSMT4-Linux");
    fs::create_dir(&data)?;
    // 与另一个实例相同的内核锁，只持有本测试私有的 inode。
    let lock = fs::File::options().write(true).create_new(true).mode(0o600).open(data.join("download.lock"))?;
    lock.lock()?;
    // PATH 不指向系统 Electron：即使锁被误放行，测试也不能打开用户窗口。
    let output = Command::new(APP).arg("desktop").env("HOME", home.path()).current_dir(home.path()).env("PATH", home.path()).output()?;
    assert!(!output.status.success());
    let terminal = std::str::from_utf8(&output.stderr)?;
    let summary = "ERROR [core.launcher] 应用启动或运行失败：下载服务正被另一个实例使用，请先退出该实例";
    let cause = io::Error::from_raw_os_error(libc::EWOULDBLOCK);
    assert!(terminal.lines().any(|line| line.ends_with(&format!(r"{summary}\n{cause}"))), "{terminal}");
    // 业务错误在文件和终端提供同一条可操作原因，不依赖 JSON 字段。
    saved_session(home.path(), &output)?;
    Ok(())
}
