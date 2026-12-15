//! 通过真实启动入口测试活动路径和数据库保护。HOME 和 XDG 只注入子进程，每个用例都有独立数据树。

mod config_document;
use rusqlite::Connection;
use std::{
    error::Error,
    fs, io,
    os::unix::{
        fs::{PermissionsExt, symlink},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};
use tempfile::TempDir;

type TestResult = Result<(), Box<dyn Error>>;
const DB: &str = "ssmt4.sqlite3";
// 保留空行、扩展字段与值两端空格，可识别意外的配置重写。
const GLOBAL: &[u8] = b"version=2\n\nlanguage=it\ncustom= a=b \n";

struct User(TempDir);

impl User {
    fn new() -> io::Result<Self> {
        tempfile::tempdir().map(Self)
    }

    fn current(&self) -> PathBuf {
        self.0.path().join(".SSMT4-Linux/config")
    }

    fn bind_roots(&self) -> TestResult {
        let output = self.command().args(["ui-preferences", "github-token"]).output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert_eq!(output.stdout, b"false");
        Ok(())
    }

    /// 两种历史目录均用与子进程一致的临时 HOME 构造。
    fn legacy(&self, base: &str) -> PathBuf {
        self.0.path().join(base).join("ssmt4-linux")
    }

    /// 独立工作目录可同时验证 HOME 无效时不会向当前目录回退。
    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
        command
            .current_dir(self.0.path())
            .env("HOME", self.0.path())
            .env("XDG_CONFIG_HOME", self.0.path().join("xdg"))
            .env_remove("SSMT4_DESKTOP_PORT")
            .env_remove(ssmt4_linux::RESOURCE_ENV)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }
}

/// 正常输出是最后一个启动步骤；仅创建目录尚不能证明数据库初始化成功。
fn started(output: Output) {
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.stdout, b"Hello, world!\n");
}

/// 失败须穿过 Core 的初始化错误链，并且发生在启动问候之前。
fn blocked(output: Output, reason: &str) {
    let message = String::from_utf8_lossy(&output.stderr);
    assert!(!output.status.success(), "{message}");
    assert!(output.stdout.is_empty());
    assert!(
        message.lines().any(|line| line.contains(reason)
            && (line.contains(" ERROR [core.lifecycle] Core 启动或关闭失败：") && line.contains("Initialization")
                || line.contains(" ERROR [core.launcher] 应用启动或运行失败："))),
        "{message}"
    );
}

/// 写入原始夹具，出错时保留具体路径。
fn seed(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

/// 逐字节核对原件，失败时记录被改变的路径。
fn assert_file(path: &Path, expected: &[u8]) -> TestResult {
    let bytes = fs::read(path)?;
    assert_eq!(bytes, expected, "{}", path.display());
    Ok(())
}

/// 通过桌面助手的真实入口反复打开配置，确认读取旧偏好和修改主题都保留其他字段。
#[test]
fn desktop_preferences_preserve_unedited_fields() -> TestResult {
    let user = User::new()?;
    user.bind_roots()?;
    let file = user.current().join("global.conf");
    // 旧格式中注释符、引号和反斜线都是用户数据，转换时不能吞掉这些字符。
    let original = [GLOBAL, b"showPlugins=true\nliteral=  # \"x\" \\path=1  \n"].concat();
    seed(&file, &original)?;
    let invoke = |args: &[&str]| user.command().arg("ui-preferences").args(args).output();
    let snapshot = |args: &[&str]| -> Result<serde_json::Value, Box<dyn Error>> { Ok(serde_json::from_slice(&invoke(args)?.stdout)?) };
    let loaded = snapshot(&[])?;
    assert_eq!(loaded["theme"], "dark");
    assert_eq!(loaded["language"], "zh-CN");
    let defaults = serde_json::json!({
        "contentOpacity": 0, "contentBlur": 0, "titlebarHeight": 32,
        "showLinks": true
    });
    assert_eq!(loaded["appearance"], defaults);
    assert_eq!(loaded["checkUpdatesOnStart"], false);
    assert_eq!(loaded["includePrereleases"], false);
    // 缺少翻译的历史语言标记只影响界面回退，主题保存仍需保留该标记。
    assert_file(&file, &original)?;
    assert!(invoke(&["theme", "light"])?.status.success());
    let changed = fs::read_to_string(&file)?;
    let fields = config_document::parse(&changed)?;
    assert_eq!(fields["language"].as_str(), Some("it"));
    assert_eq!(fields["custom"].as_str(), Some(" a=b "));
    assert_eq!(fields["literal"].as_str(), Some("  # \"x\" \\path=1  "));
    assert_eq!(fields["showPlugins"].as_str(), Some("true"));
    assert!(!invoke(&["language", "unsupported"])?.status.success());
    assert_eq!(fs::read_to_string(&file)?, changed);
    // 语言写入后再读快照，证明两次独立调用没有用旧值相互覆盖。
    assert!(invoke(&["language", "en"])?.status.success());
    // 更新开关必须显式选择，外观恢复默认不重置更新设置。
    for key in ["checkUpdatesOnStart", "includePrereleases"] {
        assert_eq!(snapshot(&[key, "true"])?[key], true);
        assert!(!invoke(&[key, "yes"])?.status.success());
    }
    let saved = snapshot(&[])?;
    assert_eq!(saved["theme"], "light");
    assert_eq!(saved["language"], "en");
    assert_eq!(saved["checkUpdatesOnStart"], true);
    assert_eq!(saved["includePrereleases"], true);
    // 越界值须在写盘前拒绝。重置清除本页字段，保留已选语言、主题与第三方字段。
    for (key, value, invalid, expected) in
        [("contentBlur", "12", "33", serde_json::json!(12)), ("showLinks", "false", "no", serde_json::json!(false))]
    {
        assert_eq!(snapshot(&[key, value])?["appearance"][key], expected);
        assert!(!invoke(&[key, invalid])?.status.success());
        assert_eq!(snapshot(&[])?["appearance"][key], expected);
    }
    assert_eq!(snapshot(&["appearance", "default"])?, saved);
    assert_eq!(snapshot(&["includePrereleases", "false"])?["includePrereleases"], false);
    assert_eq!(snapshot(&[])?["includePrereleases"], false);
    // 反复读取、修改其他偏好之后，历史扩展值仍须完整保留。
    let fields = config_document::parse(&fs::read_to_string(&file)?)?;
    assert_eq!(fields["custom"].as_str(), Some(" a=b "));
    assert_eq!(fields["literal"].as_str(), Some("  # \"x\" \\path=1  "));
    Ok(())
}

#[test]
fn desktop_settings_queries_do_not_migrate_the_config() -> TestResult {
    let user = User::new()?;
    user.bind_roots()?;
    let file = user.current().join("global.conf");
    let legacy = b"version=1\nlocale=en\nhome_game_ids=first\nhome_game_selected=first\n";
    seed(&file, legacy)?;
    for (args, key, expected) in [(&[][..], "language", "en"), (&["home-games"][..], "selected", "first")] {
        let reply = user.command().arg("ui-preferences").args(args).output()?;
        assert!(reply.status.success(), "{}", String::from_utf8_lossy(&reply.stderr));
        let settings: serde_json::Value = serde_json::from_slice(&reply.stdout)?;
        assert_eq!(settings[key], expected);
        assert_file(&file, legacy)?;
    }
    Ok(())
}

/// 令牌跨助手进程生效，状态回执、普通偏好和格式诊断都不能回显私密输入。
#[test]
fn github_token_persists_privately_until_cleared() -> TestResult {
    use std::io::Write;
    let user = User::new()?;
    let invoke = |args: &[&str], input: &[u8]| -> io::Result<Output> {
        let mut child = user.command().args(["ui-preferences", "github-token"]).args(args).stdin(Stdio::piped()).spawn()?;
        child.stdin.take().expect("测试输入管道").write_all(input)?;
        child.wait_with_output()
    };
    let file = user.current().join("github.token");
    assert_eq!(invoke(&[], b"")?.stdout, b"false");
    let sidecar = file.with_added_extension("tmp");
    seed(&sidecar, b"unrelated GitHub sidecar")?;
    for sample in [b"test_first".as_slice(), b"test_replacement"] {
        let saved = invoke(&["save"], sample)?;
        assert!(saved.status.success());
        assert_eq!(saved.stdout, b"true");
        assert!(saved.stderr.is_empty());
        assert_file(&file, sample)?;
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    }
    // 非法替换须保留前值，包括管道提前关闭和超过输入预算的情况。
    for rejected in [b"".as_slice(), b"private sample\n", &[b'x'; 257]] {
        let failed = invoke(&["save"], rejected)?;
        assert!(!failed.status.success());
        assert!(failed.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&failed.stderr).contains("private sample"));
    }
    assert_file(&file, b"test_replacement")?;
    assert_eq!(invoke(&[], b"")?.stdout, b"true");
    let prefs = user.command().arg("ui-preferences").output()?;
    assert!(prefs.status.success());
    assert!(!String::from_utf8_lossy(&prefs.stdout).contains("test_replacement"));
    assert_eq!(invoke(&["clear"], b"")?.stdout, b"false");
    assert!(!file.try_exists()?);
    assert_file(&sidecar, b"unrelated GitHub sidecar")?;
    assert_eq!(invoke(&[], b"")?.stdout, b"false");
    Ok(())
}

#[test]
fn declared_remote_account_keeps_existing_private_token() -> TestResult {
    use serde_json::{Value, json};
    let user = User::new()?;
    user.bind_roots()?;
    let file = user.current().join("nexus.token");
    let sidecar = file.with_added_extension("tmp");
    let directory = user.0.path().join(".SSMT4-Linux/resource/Mods");
    fs::create_dir_all(&sidecar)?;
    fs::create_dir_all(&directory)?;
    // 使用真实发布清单核对名称、凭据路径、许可方案及旧密钥的读取。
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("resource/Mods/sources.toml");
    fs::copy(manifest, directory.join("sources.toml"))?;
    seed(&sidecar.join("keep"), b"unrelated credential sidecar")?;
    seed(&file, b"existing-fixture-token")?;
    let invoke = |operation: Value| -> Result<Value, Box<dyn Error>> {
        let mut child = user.command().args(["ui-mod-management", "remote-mods"]).stdin(Stdio::piped()).spawn()?;
        serde_json::to_writer(child.stdin.take().expect("测试输入管道"), &json!({"game":"genshin-impact","operation":operation}))?;
        let output = child.wait_with_output()?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(output.stderr.is_empty());
        assert!(!String::from_utf8_lossy(&output.stdout).contains("fixture-token"));
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    let status = invoke(json!({"kind":"sources"}))?;
    let sources = status["providers"].as_array().expect("发布清单来源列表");
    assert_eq!(status["available"], true);
    assert_eq!(sources[0]["id"], "gamebanana");
    assert_eq!(sources[0]["name"], "GameBanana");
    assert!(sources[0]["account"].is_null());
    assert_eq!(sources[1]["id"], "nexus");
    assert_eq!(sources[1]["name"], "Nexus Mods");
    assert_eq!(sources[1]["grantScheme"], "nxm");
    assert_eq!(sources[1]["account"]["configured"], true);
    for sample in ["first-fixture-token", "replacement-fixture-token"] {
        assert_eq!(invoke(json!({"kind":"save-credential","provider":"nexus","token":sample}))?, true);
        assert_file(&file, sample.as_bytes())?;
        assert_eq!(fs::metadata(&file)?.permissions().mode() & 0o777, 0o600);
    }
    assert_eq!(invoke(json!({"kind":"clear-credential","provider":"nexus"}))?, false);
    assert!(!file.try_exists()?);
    assert_file(&sidecar.join("keep"), b"unrelated credential sidecar")
}

/// 档案引导失败可能留下 Chromium 数据，再次启动仍使用活动配置。
#[test]
fn chromium_files_do_not_block_default_config() -> TestResult {
    let user = User::new()?;
    let chromium = user.legacy(".config");
    fs::create_dir_all(chromium.join("Crashpad"))?;
    fs::create_dir(chromium.join("GPUPersistentCache"))?;
    seed(&chromium.join("Local State"), b"{}")?;
    // 正式配置已存在时，这组文件曾触发新旧位置冲突。
    user.bind_roots()?;
    seed(&user.current().join("global.conf"), GLOBAL)?;

    started(user.command().output()?);
    assert!(user.current().join(DB).is_file());
    assert_file(&user.current().join("global.conf"), GLOBAL)?;
    assert_file(&chromium.join("Local State"), b"{}")?;
    Ok(())
}

/// 即使两个旧位置都有配置，首次启动也只在应用自己的目录初始化。
#[test]
fn legacy_locations_stay_unused() -> TestResult {
    let user = User::new()?;
    let candidates = [user.legacy(".config"), user.legacy("xdg")];
    for old in &candidates {
        fs::create_dir_all(old)?;
        seed(&old.join("global.conf"), GLOBAL)?;
        // 如果程序尝试打开或搬移历史数据库，这段字节会导致初始化失败。
        seed(&old.join(DB), b"legacy database fixture")?;
    }

    started(user.command().output()?);
    assert!(user.current().join(DB).is_file());
    let current = fs::read(user.current().join("global.conf"))?;
    assert_ne!(current, GLOBAL);
    for old in candidates {
        assert_file(&old.join("global.conf"), GLOBAL)?;
        assert_file(&old.join(DB), b"legacy database fixture")?;
    }
    Ok(())
}

/// 正式位置仅有数据库日志时，启动不能用空库盖过可恢复的数据。
#[test]
fn orphaned_database_journal_stops_startup() -> TestResult {
    let user = User::new()?;
    user.bind_roots()?;
    let journal = user.current().join("ssmt4.sqlite3-shm");
    seed(&journal, b"original SHM")?;
    blocked(user.command().output()?, "缺少可核验的主库");
    assert!(!user.current().join(DB).try_exists()?);
    assert_file(&journal, b"original SHM")?;
    Ok(())
}

/// 多个 Core 同时初始化时，SQLite 基线迁移只提交一次。
#[test]
fn concurrent_processes_initialize_one_database() -> TestResult {
    let user = User::new()?;
    // 进程各自建立连接，最终历史表能辨别并发初始化是否重复应用。
    let workers = (0..8).map(|_| user.command().spawn()).collect::<io::Result<Vec<_>>>()?;
    for worker in workers {
        started(worker.wait_with_output()?);
    }
    let db = Connection::open(user.current().join(DB))?;
    let query = "SELECT count(*) FROM refinery_schema_history WHERE name='launcher'";
    let rows: i64 = db.query_row(query, [], |row| row.get(0))?;
    assert_eq!(rows, 1);
    Ok(())
}

/// 工作目录最初为空，检查子进程失败后连数据根都没有产生。
#[test]
fn missing_home_never_uses_a_valid_xdg_or_the_working_directory() -> TestResult {
    let user = User::new()?;
    blocked(user.command().env_remove("HOME").output()?, "HOME");
    blocked(user.command().env("HOME", "").output()?, "HOME");
    blocked(user.command().env("HOME", "relative").output()?, "HOME");
    assert_eq!(fs::read_dir(user.0.path())?.count(), 0);
    Ok(())
}

/// 当前配置目录和数据库文件的链接都可能把写入重定向到其他位置。
#[test]
fn redirected_current_paths_do_not_modify_targets() -> TestResult {
    let user = User::new()?;
    let other = user.0.path().join("keep");
    fs::create_dir(&other)?;
    seed(&other.join(DB), b"unrelated")?;

    let config = user.current();
    // 实际登记当前根之后才换目录，失败不能来自单纯未初始化。
    user.bind_roots()?;
    let original = user.0.path().join("original-config");
    let parked = fs::rename(&config, &original);
    parked?;
    // 首先拒绝配置目录链接，再用同一个目标验证主库链接。
    symlink(&other, &config)?;
    let blocked_link = user.command().args(["ui-preferences", "github-token"]).output()?;
    assert!(!blocked_link.status.success());
    assert!(blocked_link.stdout.is_empty());
    assert_eq!(fs::read_link(&config)?, other);
    fs::remove_file(&config)?;
    // 改名归还登记时的目录身份，第二次只改变主库的文件类型。
    let restored = fs::rename(original, &config);
    restored?;
    symlink(other.join(DB), config.join(DB))?;
    blocked(user.command().output()?, DB);
    assert_eq!(fs::read_link(config.join(DB))?, other.join(DB));
    // 两次拒绝都必须保留目标目录的原始文件与成员清单。
    assert_file(&other.join(DB), b"unrelated")?;
    assert_eq!(fs::read_dir(&other)?.count(), 1);
    Ok(())
}

#[test]
fn rejects_redirected_or_writable_control_directories() -> TestResult {
    let user = User::new()?;
    let root = user.current();
    let control = root.with_file_name("locations");
    let outside = user.0.path().join("keep");
    fs::create_dir_all(&root)?;
    fs::create_dir(&outside)?;
    let bytes = br#"{"active":{},"pending":null,"error":null}"#;
    seed(&outside.join("locations.json"), bytes)?;

    // 使用内容合法的外部索引，确保失败来自路径拒绝而非解析错误。
    symlink(&outside, &control)?;
    let mut helper = user.command();
    helper.arg("ui-storage");
    assert!(!helper.output()?.status.success());
    assert_eq!(fs::read_link(&control)?, outside);
    assert_file(&outside.join("locations.json"), bytes)?;
    // 除保留原文件外，也不能在链接目标里悄悄创建会话目录。
    assert_eq!(fs::read_dir(&outside)?.count(), 1);

    fs::remove_file(&control)?;
    fs::create_dir(&control)?;
    seed(&control.join("locations.json"), bytes)?;
    // 即使当前用户可以读写，其他用户组可写的控制目录仍不能信任。
    fs::set_permissions(&control, fs::Permissions::from_mode(0o770))?;
    let failed = helper.output()?;
    assert!(!failed.status.success(), "{failed:?}");
    assert_file(&control.join("locations.json"), bytes)?;
    assert!(!root.join(DB).try_exists()?);
    // 只恢复目录权限；原索引仍应直接可用，无需重新建立数据库。
    fs::set_permissions(&control, fs::Permissions::from_mode(0o700))?;
    let retried = helper.output()?;
    assert!(retried.status.success(), "{retried:?}");
    Ok(())
}

/// 活动配置暂时不可读时不生成数据库，恢复访问后沿用原有配置。
#[test]
fn permission_denial_stops_initialization_and_allows_retry() -> TestResult {
    let user = User::new()?;
    let config = user.current();
    user.bind_roots()?;
    seed(&config.join("global.conf"), GLOBAL)?;
    fs::set_permissions(&config, fs::Permissions::from_mode(0o000))?;
    let mut child = user.command();
    child.env("LC_ALL", "C");
    // 特权测试进程让子进程使用非特权 uid，确保内核实际执行权限检查。
    if rustix::process::geteuid().is_root() {
        child.gid(65534).uid(65534);
    }
    let failed = child.output();
    fs::set_permissions(&config, fs::Permissions::from_mode(0o700))?;
    blocked(failed?, "permission denied");
    assert!(!config.join(DB).try_exists()?);
    started(user.command().output()?);
    assert_file(&config.join("global.conf"), GLOBAL)?;
    Ok(())
}
