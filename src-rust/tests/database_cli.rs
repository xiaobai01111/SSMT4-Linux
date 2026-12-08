//! 用独立 HOME、工作树和子进程验证实际 CLI，避免修改并行测试的进程环境。
//! 进程退出码、输出和磁盘状态都核对；只测解析器无法发现启动误触存储。
use super::TestResult;
use anyhow::Context;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};

fn cli(home: &Path, worktree: &Path, args: &[&str]) -> std::io::Result<Output> {
    // 注入真实开发标志以验证生产入口不会继承开发模式。
    Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"))
        .current_dir(worktree)
        .env("HOME", home)
        .env("SSMT4_DESKTOP_PORT", "3100")
        .env(ssmt4_linux::RESOURCE_ENV, worktree.join("resource"))
        // 不接入父进程的日志回执；这些断言针对真正的命令行输出。
        .env_remove("SSMT4_NATIVE_LOG_PIPE")
        .env_remove("SSMT4_OPERATION_ID")
        .arg("db")
        .args(args)
        .output()
        .map_err(|error| std::io::Error::new(error.kind(), format!("启动 db {args:?}：{error}")))
}

fn success(output: Output) -> String {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).expect("数据库 CLI 回执必须是 UTF-8")
}

fn roots() -> anyhow::Result<(tempfile::TempDir, tempfile::TempDir)> {
    // 生产与工作树必须分别创建，不能让测试的 HOME 本身成为开发项目根。
    let home = tempfile::tempdir().context("创建测试 HOME")?;
    let worktree = tempfile::tempdir().context("创建测试工作树")?;
    fs::create_dir(worktree.path().join("resource")).context("准备可核验的开发资源目录")?;
    Ok((home, worktree))
}

#[test]
fn public_queries_are_headless_and_stateless() -> TestResult {
    let (home, worktree) = roots()?;
    let run = |arg| -> anyhow::Result<String> {
        // 清除 DISPLAY、WAYLAND_DISPLAY、XDG 路径与父进程的原生助手环境。
        let output = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"))
            .env_clear()
            .env("HOME", home.path())
            .env("SSMT4_VERSION", "not-a-build-version")
            .env("SSMT4_BUILD_HASH", "0000000")
            .current_dir(worktree.path())
            .arg(arg)
            .output()
            .with_context(|| format!("启动 {arg}"))?;
        assert_eq!(output.status.code(), Some(0), "{arg}: {}", String::from_utf8_lossy(&output.stderr));
        assert!(output.stderr.is_empty(), "{arg}: {}", String::from_utf8_lossy(&output.stderr));
        assert!(home.path().read_dir()?.next().is_none(), "{arg} 改动了 HOME");
        assert!(!worktree.path().join(".SSMT4-Linux").exists(), "{arg} 初始化了开发存储目录");
        Ok(String::from_utf8(output.stdout)?)
    };
    let help = run("--help")?;
    assert_eq!(run("-h")?, help);
    for syntax in [
        "SSMT4-Linux desktop",
        "SSMT4-Linux --help",
        "SSMT4-Linux --version",
        "SSMT4-Linux db <status|verify|migrate>",
        "SSMT4-Linux resource-update status",
        "SSMT4-Linux resource-update check [来源 id]",
        "SSMT4-Linux resource-update apply <提交号> [来源摘要]",
        "SSMT4-Linux resource-update restore [来源 id]",
        "<check-local-git|local-git|restore-local-git> <仓库目录> <引用>",
    ] {
        assert!(help.contains(syntax), "缺少公开用法：{syntax}");
    }
    for syntax in ["SSMT4-Linux dev cargo run", "SSMT4-Linux dev [Nuxt 参数]"] {
        assert_eq!(help.contains(syntax), cfg!(debug_assertions), "{syntax}");
    }
    for syntax in ["dev-status", "dev-verify", "dev-migrate", "dev-reset --confirm"] {
        assert_eq!(help.contains(syntax), cfg!(ssmt4_database_dev), "{syntax}");
    }
    for private in ["--rust-logs", "--nuxt-logs", "--ssmt4-", "ui-", "storage-bootstrap", "log-writer", "game-art"] {
        assert!(!help.contains(private), "内部用法不应公开：{private}");
    }
    let built = run("--version")?;
    let fingerprint = built.trim_end().strip_prefix(concat!(env!("SSMT4_VERSION"), "-")).context("缺少软件版本或分隔符")?;
    assert_eq!(fingerprint.len(), 7);
    assert!(fingerprint.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()));
    assert_eq!(built.trim_end(), ssmt4_linux::BUILD_ID);
    Ok(())
}

// 直接设置已发布的布局，不让被测 db 命令顺便应用带副作用的迁移待办。
fn choose_active_config(data: &Path, config: &Path) -> anyhow::Result<()> {
    let index = serde_json::to_vec(&serde_json::json!({
        "active": {"config": config}, "pending": null, "error": null,
    }))
    .context("序列化活动布局夹具")?;
    let written = fs::write(data.join("locations/locations.json"), index);
    written.context("写入活动布局夹具")
}

#[test]
fn production_uses_active_layout_even_in_development_environment() -> TestResult {
    // 继承开发环境与显式选择生产库必须有相同结果。
    let (home, worktree) = roots()?;
    let run = |args: &[&str]| cli(home.path(), worktree.path(), args);
    let default = home.path().join(".SSMT4-Linux");
    assert!(!run(&["migrate", "--rust-logs=debug"])?.status.success());
    #[cfg(not(ssmt4_database_dev))]
    for args in [&["dev-status"][..], &["dev-verify"], &["dev-migrate"], &["dev-reset", "--confirm"]] {
        assert!(!run(args)?.status.success());
    }
    assert!(!default.exists());

    // 状态可在真正首启前报告 V0，校验不会为此创建任何活动目录。
    assert!(success(run(&["status"])?).contains("mode: production"));
    assert!(!run(&["verify"])?.status.success());
    assert!(!default.exists());
    success(run(&["migrate"])?);

    // 用真实迁移发表独立配置根，不为旧索引夹具绕过身份门禁。
    let config = home.path().join("alternate-config");
    fs::create_dir(&config).context("准备迁移目的配置目录")?;
    let storage = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"))
            .current_dir(home.path())
            .env("HOME", home.path())
            .env_remove("SSMT4_DESKTOP_PORT")
            .env_remove(ssmt4_linux::RESOURCE_ENV)
            .env_remove("SSMT4_NATIVE_LOG_PIPE")
            .args(args)
            .output()
    };
    // 先提交选择，再由真实启动入口核对目的目录并发布，不在测试中改写库的固定名。
    success(storage(&["ui-storage", "set", "config", config.to_str().context("测试配置路径")?])?);
    let applied: serde_json::Value = serde_json::from_str(&success(storage(&["storage-bootstrap"])?))?;
    assert_eq!(applied["active"]["config"], config.to_str().unwrap());
    assert_eq!(applied["error"], serde_json::Value::Null);
    // 未提交的布局不能影响 db；发布后状态、写入和独立核验应指向同一个目录。
    let path = config.join("ssmt4.sqlite3");
    let status = success(run(&["status"])?);
    assert!(status.contains("mode: production") && status.contains(path.to_string_lossy().as_ref()));
    assert!(success(run(&["migrate"])?).contains("migrate: ok"));
    assert!(path.exists());
    assert!(success(run(&["verify"])?).contains("verify: ok"));
    assert!(!worktree.path().join(".SSMT4-Linux").exists());
    Ok(())
}

#[test]
fn unverified_legacy_layout_is_not_adopted_by_database_commands() -> TestResult {
    let (home, worktree) = roots()?;
    let data = home.path().join(".SSMT4-Linux");
    let config = home.path().join("unverified-config");
    fs::create_dir(&config)?;
    fs::create_dir_all(data.join("locations"))?;
    // 索引中有路径却没有核验凭证，不能作为数据库命令的活动目录。
    choose_active_config(&data, &config)?;
    let index = data.join("locations/locations.json");
    let index_before = fs::read(&index)?;
    let db = config.join("ssmt4.sqlite3");
    let original_connection = rusqlite::Connection::open(&db).context("打开未核验布局中的原库")?;
    original_connection.execute_batch("CREATE TABLE original (id); INSERT INTO original VALUES (42);")?;
    drop(original_connection);
    let original = fs::read(&db)?;
    // 每个命令都可能改索引或触碰 SQLite；逐次读取现场而不是只检查最终状态。
    for action in ["status", "verify", "migrate"] {
        assert!(!cli(home.path(), worktree.path(), &[action])?.status.success(), "{action}");
        let rejected_index = fs::read(&index)?;
        let rejected_db = fs::read(&db)?;
        assert_eq!(rejected_index, index_before);
        assert_eq!(rejected_db, original);
        // 即使文件字节不变，也不应该在未核验目录创建 WAL 或其它伴随文件。
        assert_eq!(fs::read_dir(&config)?.count(), 1);
    }
    Ok(())
}

#[cfg(ssmt4_database_dev)]
const LEAVE_WAL: &str = "SSMT4_DB_CLI_TEST_LEAVE_WAL";

#[cfg(ssmt4_database_dev)]
#[test]
fn development_requires_confirmation_and_exclusive_access() -> TestResult {
    let (home, worktree) = roots()?;
    let run = |args: &[&str]| cli(home.path(), worktree.path(), args);
    let dev = worktree.path().join(".SSMT4-Linux");
    let prod = home.path().join(".SSMT4-Linux");
    let path = dev.join("config/ssmt4.sqlite3");
    // 缺少确认或携带任意路径都必须在第一次创建目录前拒绝。
    assert!(!run(&["dev-reset"])?.status.success());
    let supplied = path.to_string_lossy();
    assert!(!run(&["dev-reset", "--confirm", supplied.as_ref()])?.status.success());
    assert!(!dev.exists() && !prod.exists());
    assert!(success(run(&["dev-status"])?).contains("mode: development"));
    assert!(!run(&["dev-verify"])?.status.success());
    assert!(!path.exists() && !prod.exists());
    // 首次迁移前确认开发只读入口没有创建生产或开发数据库。
    success(run(&["dev-migrate"])?);

    // 桌面租约和直接 SQLite 读者分别覆盖两层独占保护。
    let lease = fs::File::open(dev.join("locations/sessions")).context("打开开发会话租约目录")?;
    lease.lock_shared().context("模拟运行中的桌面")?;
    assert!(!run(&["dev-reset", "--confirm"])?.status.success());
    drop(lease);
    let sqlite = rusqlite::Connection::open(&path).context("打开独立的 SQLite 读者")?;
    sqlite.execute_batch("BEGIN; SELECT count(*) FROM sqlite_schema;").context("固定 SQLite 读快照")?;
    assert!(!run(&["dev-reset", "--confirm"])?.status.success());
    drop(sqlite);
    // 两次拒绝均不能移走或损坏原开发数据库。
    success(run(&["dev-verify"])?);
    Ok(())
}

#[cfg(ssmt4_database_dev)]
#[test]
fn development_reset_keeps_wal_backup_and_leaves_production_untouched() -> TestResult {
    // 调用实际程序发布新库，fixture 仅用于制造一个不能从旧主库单独还原的已提交事务。
    if let Some(path) = std::env::var_os(LEAVE_WAL) {
        return leave_committed_wal(Path::new(&path)).map_err(Into::into);
    }
    let (home, worktree) = roots()?;
    let run = |args: &[&str]| cli(home.path(), worktree.path(), args);
    success(run(&["dev-migrate"])?);
    success(run(&["migrate"])?);
    let path = worktree.path().join(".SSMT4-Linux/config/ssmt4.sqlite3");
    let production = home.path().join(".SSMT4-Linux/config/ssmt4.sqlite3");
    let before = production_bytes(&production)?;
    // 生产字节先于子进程和重置读取，防止两个入口偷偷复用同一份库。

    // 通过同一个测试 harness 模拟 SQLite 进程异常退出，不依赖外部 sqlite3 命令。
    let harness = std::env::current_exe().context("定位测试子进程入口")?;
    let child = Command::new(harness)
        .args(["--exact", "database_cli::development_reset_keeps_wal_backup_and_leaves_production_untouched"])
        .env(LEAVE_WAL, &path)
        .output()
        .context("启动保留 WAL 的测试子进程")?;
    assert!(child.status.success(), "{}", String::from_utf8_lossy(&child.stderr));
    let wal = path.with_file_name("ssmt4.sqlite3-wal");
    assert!(wal.exists());
    let receipt = success(run(&["dev-reset", "--confirm"])?);
    assert_wal_in_backup(&receipt)?;
    assert!(!wal.exists());
    success(run(&["dev-verify"])?);
    assert_eq!(production_bytes(&production)?, before);
    Ok(())
}

#[cfg(ssmt4_database_dev)]
fn leave_committed_wal(path: &Path) -> anyhow::Result<()> {
    let db = rusqlite::Connection::open(path).context("打开写入 WAL 的夹具数据库")?;
    db.execute_batch(
        "PRAGMA journal_mode = WAL; PRAGMA wal_autocheckpoint = 0;
        CREATE TABLE reset_witness (value TEXT); INSERT INTO reset_witness VALUES ('only in WAL');",
    )
    .context("提交留在 WAL 中的证据行")?;
    // 不运行析构：SQLite 正常关闭会检查点并掩盖 WAL 备份缺陷。
    std::process::exit(0)
}

#[cfg(ssmt4_database_dev)]
fn assert_wal_in_backup(receipt: &str) -> anyhow::Result<()> {
    // 文件存在不足以证明备份有效；核对一个只通过 WAL 才能观察到的值。
    let backup = receipt.lines().find_map(|line| line.strip_prefix("backup: ")).context("重置回执必须指出备份文件")?;
    let saved = rusqlite::Connection::open(backup).context("打开重置备份")?;
    let query = saved.query_row("SELECT value FROM reset_witness", [], |row| row.get(0));
    let witness: String = query.context("从备份读取只写入 WAL 的证据行")?;
    assert_eq!(witness, "only in WAL");
    Ok(())
}

#[cfg(ssmt4_database_dev)]
fn production_bytes(path: &Path) -> anyhow::Result<Vec<u8>> {
    let result = fs::read(path);
    result.with_context(|| format!("读取生产数据库 {}", path.display()))
}

#[cfg(ssmt4_database_dev)]
#[test]
fn development_commands_reject_production_config_override() -> TestResult {
    let (home, worktree) = roots()?;
    let run = |args: &[&str]| cli(home.path(), worktree.path(), args);
    success(run(&["dev-migrate"])?);
    success(run(&["migrate"])?);
    let dev = worktree.path().join(".SSMT4-Linux");
    let config = home.path().join(".SSMT4-Linux/config");
    let production = config.join("ssmt4.sqlite3");
    let before = production_bytes(&production)?;
    // 检查生产库原字节而非仅检查退出码，防止误写之后才返回错误。
    // 直接写索引绕开设置页面，确保保护位于实际命令入口。
    choose_active_config(&dev, &config)?;
    for args in [&["dev-status"][..], &["dev-migrate"], &["dev-reset", "--confirm"]] {
        let rejected = run(args)?;
        assert!(!rejected.status.success());
        // 出错原因必须是布局重叠，而不是写入生产后遇到 SQLite 错误。
        assert!(String::from_utf8_lossy(&rejected.stderr).contains("重叠"));
    }
    assert_eq!(production_bytes(&production)?, before);
    Ok(())
}
