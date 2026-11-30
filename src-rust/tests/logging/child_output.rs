//! 桌面开发入口必须接管原始 stdout 和 stderr，测试直接比较整段输出及会话文件。

use super::*;
use std::os::unix::fs::symlink;

fn run(mode: &str) -> Result<String, Box<dyn std::error::Error>> {
    // HOME 与工作树分离，Nuxt 只从本次启动的项目相对路径找到。
    let home = tempfile::tempdir()?;
    let project = tempfile::tempdir()?;
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/logging/fixtures");
    let bin = project.path().join("node_modules/nuxt/bin");
    fs::create_dir_all(&bin)?;
    seed_worktree(project.path())?;
    symlink(fixture.join("nuxt.mjs"), bin.join("nuxt.mjs"))?;
    let output = Command::new(APP)
        .args(["dev", "cargo", "run"])
        .env("SSMT4_TEST_PROCESS_OUTPUT", mode)
        .env("SSMT4_TEST_STORAGE_MODE", "development")
        .env("SSMT4_ELECTRON", fixture.join("electron"))
        .env("HOME", home.path())
        .current_dir(project.path())
        .output()?;
    assert_eq!(output.status.success(), mode != "crash", "{output:?}");
    // 宿主的 stdout 不能成为绕过会话格式的旁路。
    assert!(output.stdout.is_empty());
    // 包括首次下载服务日志和最终退出记录，两端必须共用同一会话。
    let saved = saved_session(project.path(), &output)?;
    assert!(project.path().join(".SSMT4-Linux/Metadata/index.sqlite3").is_file());
    assert!(project.path().join(".SSMT4-Linux/locations/metadata-v1").is_file());
    // 即使没有修改布局，也不能在生产 HOME 创建开发用的租约或恢复标记。
    for path in [".SSMT4-Linux", ".ssmt4-linux-locations"] {
        assert!(!home.path().join(path).try_exists()?);
    }
    assert!(!saved.contains('\x1b'));
    Ok(saved)
}

#[test]
fn dev_collects_frontend_warnings_and_chromium_without_frontend_debug() -> TestResult {
    let logs = run("normal")?;
    assert!(logs.contains("DEBUG [core.diagnostics] 已启用 Rust 调试日志"));
    // 原生调试已开启，Nuxt 的普通进度仍不应通过页面诊断门限。
    assert!(!logs.contains("Vite client built"));
    assert!(!logs.contains("watching synthetic source files"));
    for message in [
        "WARNING [frontend] Nuxt 开发服务器诊断：[warn] deprecated option",
        "ERROR [frontend] Nuxt 开发服务器诊断：[fatal] compiler unavailable",
        "ERROR [electron.chromium] Chromium 运行时诊断：vaInitialize failed: unknown libva error",
        "WARNING [electron.chromium] Chromium 运行时诊断：driver warning",
        "Nuxt 开发服务器诊断：■ Failed to compile /home/test-user/dev project/src/App.vue",
        r"\n  at compile (/home/test-user/dev project/src/App.vue:9:4)",
        r"Nuxt 开发服务器诊断：[error] HTTP request rejected\n  Authorization: Bearer synthetic-http-bearer\n  Upstream detail:\tconnection reset",
        "Nuxt 开发服务器诊断：Error: compiler shutdown diagnostic",
    ] {
        assert!(logs.contains(message), "缺少 {message}：{logs}");
    }
    Ok(())
}

#[test]
fn devtools_requests_keep_the_hint_and_original_codes() -> TestResult {
    let logs = run("auth")?;
    // 授权 URL、延迟送达的手动授权码以及后续错误都必须保留。
    assert_eq!(logs.matches("运行 pnpm devtools:auth").count(), 2, "{logs}");
    for message in [
        "> http://127.0.0.1:3000/__nuxt_devtools__/auth?token=FakeConsoleA1234",
        "│  http://127.0.0.1:3000/__nuxt_devtools__/auth?token=FakeConsoleU5678  │",
        "> Or manually copy and paste the following token:",
        "> FakeConsoleA1234",
        "│  FakeConsoleU5678  │",
    ] {
        assert!(logs.contains(message), "缺少 {message}：{logs}");
    }
    assert!(logs.contains("[error] after permission requests"));
    Ok(())
}

#[test]
fn drains_failed_server_and_hides_oversized_lines() -> TestResult {
    let logs = run("crash")?;
    // 编译器最后一条诊断没有换行，退出时仍须保留它和真实退出码。
    assert!(logs.contains("SyntaxError: invalid route"));
    assert!(logs.contains("子进程输出超过长度限制，已省略整条内容"));
    assert!(!logs.contains("private-tail"));
    assert!(logs.lines().any(|line| line.contains("ERROR [core.launcher]") && line.contains("23")));
    Ok(())
}
