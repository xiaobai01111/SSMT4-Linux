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
    let mut command = Command::new(APP);
    use_versioned_electron(&mut command, project.path(), "electron43")?;
    let output = command
        .args(["dev", "cargo", "run"])
        .env("SSMT4_TEST_PROCESS_OUTPUT", mode)
        .env("SSMT4_TEST_STORAGE_MODE", "development")
        .env("SSMT4_TEST_NO_VIEW", "1")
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
        "ERROR [electron] ELECTRON_DESKTOP_BOOTSTRAP 初始化桌面运行环境失败",
        "Nuxt 开发服务器诊断：■ Failed to compile /home/test-user/dev project/src/App.vue",
        "ERROR [frontend] Nuxt 开发服务器诊断：[REDACTED]",
        r"\n  at compile (/home/test-user/dev project/src/App.vue:9:4)",
        "Nuxt 开发服务器诊断：Error: compiler shutdown diagnostic",
    ] {
        assert!(logs.contains(message), "缺少 {message}：{logs}");
    }
    assert!(!logs.contains("synthetic-http-bearer"), "{logs}");
    Ok(())
}

#[test]
fn devtools_requests_log_only_the_fixed_hint() -> TestResult {
    let logs = run("auth")?;
    let prompts: Vec<_> = logs.lines().filter(|line| line.contains("Nuxt DevTools 请求授权")).collect();
    assert_eq!(prompts.len(), 2, "{logs}");
    assert!(prompts.iter().all(|line| line.ends_with("运行 pnpm devtools:auth，将授权码粘贴回面板。")), "{logs}");
    for private in
        ["FakeConsoleA1234", "FakeConsoleU5678", "/__nuxt_devtools__/auth", "Or manually copy and paste", "private-browser-description"]
    {
        assert!(!logs.contains(private), "{logs}");
    }
    assert!(logs.contains("[error] after permission requests"));
    Ok(())
}

#[test]
fn explicit_devtools_auth_keeps_the_code_outside_session_logging() -> TestResult {
    // 仅向显式查询脚本提供私有 XDG 路径，不触碰真实开发者的认证文件。
    let config = tempfile::tempdir()?;
    let directory = config.path().join(".nuxt/devtools");
    fs::create_dir_all(&directory)?;
    let written = fs::write(directory.join("dev-auth-token.txt"), "explicit-test-token");
    written?;
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/dev/devtools-auth.sh");
    let output = Command::new("sh").arg(script).env("XDG_CONFIG_HOME", config.path()).output()?;
    // 显式查询允许向调用者交付认证码，但它不能进入诊断流。
    assert!(output.status.success(), "{output:?}");
    assert_eq!(output.stdout, b"explicit-test-token\n");
    assert!(output.stderr.is_empty(), "{output:?}");
    Ok(())
}

#[test]
fn direct_helper_stderr_redacts_credentials_and_preserves_failure_status() -> TestResult {
    let project = tempfile::tempdir()?;
    // 伪凭据位于路径中，用于核对短命助手也使用同一脱敏边界。
    let path = project.path().join("checkout --token=helper-cli-secret");
    fs::create_dir(&path)?;
    // 缺少开发资源会在创建写者前让真实入口回退到短命助手的 stderr。
    let output = Command::new(APP)
        .args(["dev", "cargo", "run"])
        .current_dir(path)
        .env("HOME", project.path())
        .env_remove("SSMT4_DESKTOP_BUSINESS")
        .env_remove("SSMT4_NATIVE_LOG_PIPE")
        .env_remove("SSMT4_OPERATION_ID")
        .output()?;
    assert_native_failure(&output)?;
    assert!(!project.path().join(".SSMT4-Linux").exists());
    Ok(())
}

fn assert_native_failure(output: &Output) -> TestResult {
    // 脱敏只作用于显示文本，不能把原本的失败改判为成功或改写退出码。
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    assert!(output.stdout.is_empty(), "{output:?}");
    let stderr = std::str::from_utf8(&output.stderr)?;
    assert!(stderr.contains("NATIVE_HELPER") && stderr.contains("NotFound"), "{stderr}");
    assert!(!stderr.contains("helper-cli-secret"), "{stderr}");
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
