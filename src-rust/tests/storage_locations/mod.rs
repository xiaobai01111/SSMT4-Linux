//! 使用独立 HOME 运行真实二进制，测试目录计划、活动会话和带 WAL 的数据库迁移。

#[path = "../config_document.rs"]
mod config_document;
mod download_limits;
mod download_relocation;
mod fixed_roots;
#[path = "../../server/download/http_fixture.rs"]
mod http_fixture;
mod installations;
mod metadata;
mod upgrade;
mod volume_authority;

use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    process::{Command, Output},
};

const CONTROL: &str = ".SSMT4-Linux/locations";

/// 仅对子进程注入测试目录，不修改测试程序的 HOME 或图形会话设置。
fn command(home: &Path) -> Command {
    isolated(Command::new(env!("CARGO_BIN_EXE_ssmt4-linux")), home)
}

fn isolated(mut command: Command, home: &Path) -> Command {
    command
        .env("HOME", home)
        .current_dir(home)
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove(ssmt4_linux::RESOURCE_ENV)
        .env_remove("SSMT4_NATIVE_LOG_PIPE")
        .env("XDG_CONFIG_HOME", home.join("xdg"))
        // Proton 发现还会读取外部 Steam 和 UMU 位置；这些路径也限于夹具 HOME。
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_DIRS", home.join("system-data"))
        .env_remove("STEAM_COMPAT_CLIENT_INSTALL_PATH")
        .env_remove("STEAM_COMPAT_LIBRARY_PATHS")
        // 不能让开发机上的运行时缓存或同步进程参与目录切换。
        .env_remove("UMU_FOLDERS_PATH")
        .env_remove("SSMT4_DOWNLOAD_SOCKET");
    command
}

fn run(home: &Path, args: &[&str]) -> io::Result<Output> {
    command(home).args(args).output()
}

// 成功回执必须是可解析的完整 JSON；真实助手的诊断帮助定位错误。
fn reply(home: &Path, args: &[&str]) -> io::Result<Value> {
    let result = run(home, args)?;
    if !result.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&result.stderr).into_owned()));
    }
    Ok(serde_json::from_slice(&result.stdout)?)
}

// 模拟窗口拿到目录后一项资源被撤销。失效选择不得写入，清理旧入口不依赖已丢失的资源。
#[test]
fn dock_rechecks_the_active_catalog_before_writing() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let cli = |args: &[&str]| reply(home.path(), args);
    let window = |action| {
        // 桌面请求未附带诊断号时，登记检查同样不能跳过。
        command(home.path()).args(["ui-preferences", "desktop-home-games", action, "retired"]).output()
    };
    for action in ["add", "select"] {
        let refused = window(action)?;
        assert!(!refused.status.success());
        assert!(String::from_utf8_lossy(&refused.stderr).contains("找不到此游戏的登记"));
    }
    let read = ["ui-preferences", "home-games"];
    assert!(cli(&read)?["selected"].is_null());
    // 使用同一个窗口标识，登记后才可写入，资源撤销后仍能移除旧入口。
    let config = cli(&["ui-storage"])?;
    let directory = config["active"]["config"].as_str().ok_or("缺少配置目录")?;
    let db = Connection::open(Path::new(directory).join("ssmt4.sqlite3"))?;
    db.execute_batch("INSERT INTO game_resources VALUES ('retired','Game','示例',1,'index','icon','','[]','','','rev')")?;
    assert!(window("select")?.status.success());
    assert_eq!(cli(&read)?["selected"], "retired");
    db.execute_batch("DELETE FROM game_resources WHERE id='retired'")?;
    assert!(window("remove")?.status.success());
    assert!(cli(&read)?["selected"].is_null());
    Ok(())
}

/// 每次调用都启动独立助手，验证首页切换、重复添加及移除后重启的持久化结果。
#[test]
fn restores_home_games_and_selection() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let call = |args: &[&str]| {
        let mut command = vec!["ui-preferences", "home-games"];
        command.extend_from_slice(args);
        reply(home.path(), &command)
    };
    let empty = serde_json::json!({"ids": [], "selected": null});
    assert_eq!(call(&[])?, empty);
    // 重新选择较早的游戏要保留原来的排序，也不能在启动栏产生第二个图标。
    for id in ["first", "second", "first"] {
        call(&["add", id])?;
    }
    let both = serde_json::json!({"ids": ["first", "second"], "selected": "first"});
    assert_eq!(call(&[])?, both);
    // 库内添加已有游戏不能抢占工作区；显式切换则要立即保存选择。
    assert_eq!(call(&["select", "second"])?["selected"], "second");
    assert_eq!(call(&["add", "first"])?["selected"], "second");
    assert_eq!(call(&["select", "first"])?, both);
    assert!(call(&["select", "../other"]).is_err());
    assert_eq!(call(&[])?, both);
    call(&["remove", "first"])?;
    assert_eq!(call(&[])?, serde_json::json!({"ids": ["second"], "selected": "second"}));
    call(&["remove", "second"])?;
    assert_eq!(call(&[])?, empty);
    Ok(())
}

/// 所有目录选择都走与 Electron 相同的窄范围命令。
fn plan(home: &Path, key: &str, to: &Path) -> io::Result<Value> {
    reply(home, &["ui-storage", "set", key, to.to_str().unwrap()])
}

/// 夹具写入失败保留具体位置，便于区分磁盘准备与被测宿主失败。
fn sample(path: impl AsRef<Path>, text: &str) -> io::Result<()> {
    let path = path.as_ref();
    let written = fs::write(path, text);
    written.map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))
}

/// 先由真实初始化创建数据库，再附上可区分来源的配置、日志和窗口数据。
fn seed(home: &Path) -> io::Result<PathBuf> {
    // 固定日志目录也承载升级前的原件；布局迁移不得改动它们。
    let root = home.join(".SSMT4-Linux");
    fs::create_dir_all(&root)?;
    let result = run(home, &[])?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    fs::create_dir(root.join("electron"))?;
    sample(root.join("electron/profile"), "会话数据")?;
    fs::create_dir_all(root.join("logs"))?;
    sample(root.join("logs/custom.log"), "日志原件")?;
    reply(home, &["ui-preferences", "language", "en"])?;
    Ok(root)
}

// 不同文件系统可能分配相同的 inode 号。
fn identity(path: &Path) -> io::Result<(u64, u64)> {
    let metadata = fs::metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

// 在独立夹具中保持连接打开，复制数据库崩溃时可能留下的主库和 WAL 镜像。
fn wal_fixture(home: &Path, config: &Path, external: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let db = Connection::open(config.join("ssmt4.sqlite3"))?;
    // 固定读事务，独立写者退出时不能 checkpoint 并移走这一代 WAL。
    db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; BEGIN; SELECT path FROM proton_imports;")?;
    // 走实际写者保留恢复凭据，同时用独立连接保持已提交的 WAL。
    reply(home, &["ui-proton", "import", external.to_str().unwrap()])?;
    assert!(fs::metadata(config.join("ssmt4.sqlite3-wal"))?.len() > 32);
    let names = ["ssmt4.sqlite3", "ssmt4.sqlite3-wal", "ssmt4.sqlite3-shm"];
    for name in names {
        fs::copy(config.join(name), temp.path().join(name))?;
    }
    drop(db);
    // 最后一个连接关闭会回收 WAL；把同一世代的三份原件放回。
    for name in names {
        fs::copy(temp.path().join(name), config.join(name))?;
    }
    Ok(())
}

#[test]
fn moves_root_and_independent_children_with_committed_wal() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let external = home.path().join("已在 WAL 提交的外部工具");
    fs::create_dir(&external)?;
    let launcher = external.join("proton");
    sample(&launcher, "#!/bin/false\n")?;
    fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755))?;
    wal_fixture(home.path(), &root.join("config"), &external)?;
    let data = home.path().join("新 主目录");
    // 两项独立的目标各自发布，但必须通过一次索引提交一起生效。
    let config = home.path().join("单独配置");
    for directory in [&data, &config] {
        fs::create_dir(directory)?;
    }
    // 主目录变化会带动继承的子目录。再次选择配置只更新相应字段。
    plan(home.path(), "data", &data)?;
    let intended = plan(home.path(), "config", &config)?;
    assert_eq!(intended["active"]["data"], root.to_str().unwrap());
    assert_eq!(intended["next"]["logs"], root.join("logs").to_str().unwrap());
    // 离线启动一次性发布全部目标，回执同时核对生效状态。
    let applied = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(applied["error"], Value::Null);
    assert_eq!(applied["pending"], false);
    assert_eq!(fs::read_to_string(data.join("electron/profile"))?, "会话数据");
    assert_eq!(fs::read_to_string(root.join("logs/custom.log"))?, "日志原件");
    assert!(!data.join("logs").try_exists()?);
    // 检查实际业务行而非数据库文件仅仅存在，再通过原生助手修改新目录中的配置。
    let local = reply(home.path(), &["ui-proton", "local"])?;
    let imported =
        local["versions"].as_array().unwrap().iter().find(|v| v["path"].as_str() == external.to_str()).expect("WAL 中的导入记录");
    assert_eq!(imported["imported"], true);
    assert_eq!(imported["managed"], false);
    // 自定义运行库只登记绝对位置，数据卷迁移不取得外部程序的文件所有权。
    assert_eq!(fs::read_to_string(launcher)?, "#!/bin/false\n");
    assert_eq!(reply(home.path(), &["ui-preferences", "theme", "light"])?["language"], "en");
    let fields = config_document::parse(&fs::read_to_string(config.join("global.conf"))?)?;
    assert_eq!(fields["theme"].as_str(), Some("light"));
    assert!(run(home.path(), &[])?.status.success());
    Ok(())
}

#[test]
fn defers_live_sessions_and_recovers_from_target_conflicts() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let destination = home.path().join("new-data");
    fs::create_dir(&destination)?;
    plan(home.path(), "data", &destination)?;
    // 模拟另一原生会话仍持有相同的共享内核租约。
    let other = fs::File::open(home.path().join(CONTROL).join("sessions"))?;
    other.lock_shared()?;
    let held = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(held["pending"], true);
    assert!(fs::read_dir(&destination)?.next().is_none());
    drop(other);
    sample(destination.join("existing"), "用户文件")?;
    // 内容吻合但叶条目是链接，仍不是本次计划留下的完成标记。
    let index = fs::File::open(home.path().join(CONTROL).join("locations.json"))?;
    let state: Value = serde_json::from_reader(index)?;
    let id = state["pending"]["id"].as_str().expect("活动计划编号");
    let marker = destination.join(format!(".ssmt4-transfer-{id}"));
    let foreign = home.path().join("外部标记");
    sample(&foreign, id)?;
    std::os::unix::fs::symlink(&foreign, &marker)?;
    // 保存计划后才出现的冲突也必须阻止发布，错误可在下一次打开设置时查看。
    let failed = reply(home.path(), &["storage-bootstrap"])?;
    assert!(failed["error"].as_str().unwrap().contains("非空"));
    assert_eq!(failed["errorCode"], "STORAGE_DESTINATION_NOT_EMPTY");
    assert_eq!(failed["errorParams"]["path"], destination.to_str().unwrap());
    assert_eq!(fs::read_to_string(root.join("logs/custom.log"))?, "日志原件");
    // 用户内容原封不动，消除冲突后同一计划可安全重试。
    assert_eq!(fs::read_link(&marker)?, foreign);
    fs::remove_file(marker)?;
    let moved = fs::rename(destination.join("existing"), home.path().join("original"));
    moved?;
    let success = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(success["active"]["data"], destination.to_str().unwrap());
    assert_eq!(fs::read_to_string(destination.join("electron/profile"))?, "会话数据");
    assert_eq!(fs::read_to_string(root.join("logs/custom.log"))?, "日志原件");
    assert_eq!(fs::read_to_string(home.path().join("original"))?, "用户文件");
    Ok(())
}

#[test]
fn leaves_prior_custom_log_roots_and_pending_log_destinations_intact() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let old = home.path().join("原日志");
    let destination = home.path().join("计划日志");
    for path in [&old, &destination] {
        fs::create_dir(path)?;
        sample(path.join("old.log"), "日志原件")?;
    }
    // 旧版日志字段即使还在已升级的索引中，也不能授权移动日志原件。
    let index = root.join("locations/locations.json");
    let mut state: Value = serde_json::from_reader(fs::File::open(&index)?)?;
    state["active"]["logs"] = serde_json::json!(old);
    state["active"]["platform_logs"] = serde_json::json!(home.path().join("old-xdg/logs"));
    state["pending"] = serde_json::json!({"id": "1-2", "next": {"logs": destination}, "parents": []});
    sample(index, &serde_json::to_string(&state)?)?;
    let active = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(active["active"]["logs"].as_str(), root.join("logs").to_str());
    assert_eq!(active["pending"], false);
    assert_eq!(active["error"], Value::Null);
    assert!(plan(home.path(), "logs", &destination).is_err());
    for path in [&old, &destination] {
        assert_eq!(fs::read_to_string(path.join("old.log"))?, "日志原件");
    }
    Ok(())
}

/// 窗口发起的重启必须先释放上一会话的服务锁与日志句柄，再完成真实的目录迁移。
#[test]
fn supervised_restart_reopens_existing_files_in_the_selected_directory() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let destination = home.path().join("storage");
    fs::create_dir(&destination)?;
    // 两轮都使用原生下载宿主，替身只承担窗口发起重启与报告新路径。
    let output = command(home.path())
        .arg("desktop")
        .env("SSMT4_ELECTRON", Path::new(env!("CARGO_MANIFEST_DIR")).join("src-rust/tests/logging/fixtures/electron"))
        .env("SSMT4_TEST_STORAGE_RESTART", &destination)
        .output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    // 由第二个窗口写入的路径也要与索引实际启用的配置目录一致。
    assert_eq!(fs::read_to_string(destination.join("restarted"))?, destination.join("config").to_str().unwrap());
    assert_eq!(fs::read_to_string(home.path().join(".local/share/ssmt4-linux/electron/profile"))?, "会话数据");
    assert!(!destination.join("electron").try_exists()?);
    assert!(!root.join("electron").try_exists()?);
    assert_eq!(fs::read_to_string(root.join("logs/custom.log"))?, "日志原件");
    Ok(())
}

/// 主目录内有同名历史配置时，两份原件都要保留，不能把它们写进同一个新数据库。
#[test]
fn refuses_to_merge_an_unmanaged_folder_with_an_independent_config() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let stored = home.path().join("自定义配置");
    let data = home.path().join("新主目录");
    fs::create_dir(&stored)?;
    fs::create_dir(&data)?;
    plan(home.path(), "config", &stored)?;
    assert_eq!(reply(home.path(), &["storage-bootstrap"])?["error"], Value::Null);
    // 模拟另一个工具后来在已停用的 config 名称下保存了自己的文件。
    fs::create_dir(root.join("config"))?;
    sample(root.join("config/existing"), "另一份原件")?;
    plan(home.path(), "data", &data)?;
    reply(home.path(), &["ui-storage", "set", "config"])?;
    let held = reply(home.path(), &["storage-bootstrap"])?;
    assert!(held["error"].as_str().unwrap().contains("其他来源"));
    assert_eq!(held["errorCode"], "STORAGE_DESTINATION_CONTAINS_OTHER_DATA");
    assert_eq!(held["errorParams"]["path"], data.join("config").to_str().unwrap());
    assert_eq!(held["active"]["config"], stored.to_str().unwrap());
    assert_eq!(fs::read_to_string(root.join("config/existing"))?, "另一份原件");
    assert!(fs::read_dir(data)?.next().is_none());
    Ok(())
}
