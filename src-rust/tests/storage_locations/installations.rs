//! 磁盘副本会分配新 inode。已安装版本按相对路径找回，依赖旧身份的短期意图则阻止复制。

use super::{CONTROL, isolated, plan, reply, run, sample, seed};
use rusqlite::{Connection, OpenFlags, auto_extension, ffi};
use serde_json::Value;
use std::{
    env,
    ffi::{CStr, c_char, c_int},
    fs, io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

const ID: &str = "fixture.1.2";
const RELATIVE: &str = "Proton/Fixture/v1";

// 同一条登记在两个活动布局中都必须还原为真实版本路径，而不是旧绝对路径。
fn local(home: &Path, root: &Path) -> io::Result<()> {
    let list = reply(home, &["ui-proton", "local"])?;
    assert_eq!(list["directory"], root.join("Proton").to_str().unwrap());
    let versions = list["versions"].as_array().unwrap();
    let entry = versions.iter().find(|v| v["id"] == ID).expect("已提交的安装");
    assert_eq!(entry["path"], root.join(RELATIVE).to_str().unwrap());
    assert_eq!(entry["managed"], true);
    Ok(())
}

/// 夹具只提供发布树，不手建数据库登记；首次离线扫描负责核实收据和真实启动器。
fn install(home: &Path) -> io::Result<PathBuf> {
    let root = seed(home)?;
    let installed = root.join(RELATIVE);
    write_bundle(&installed)?;
    local(home, &root)?;
    Ok(root)
}

fn write_bundle(tree: &Path) -> io::Result<()> {
    // 归属可由收据核实，启动器的可执行位另行决定该版本是否可以运行。
    fs::create_dir_all(tree)?;
    sample(tree.join(".ssmt4-proton.toml"), &format!("id='{ID}'\nversion='v1'\nfamily='Fixture'\n"))?;
    let launcher = tree.join("proton");
    sample(&launcher, "#!/bin/sh\n")?;
    fs::set_permissions(launcher, fs::Permissions::from_mode(0o755))
}

// 只读打开，备份不存在时不生成新库，断言覆盖真实安装行而非文件存在性。
fn count(config: &Path) -> rusqlite::Result<i64> {
    let db = Connection::open_with_flags(config.join("ssmt4.sqlite3"), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.query_row("SELECT count(*) FROM managed_installations WHERE kind='proton' AND release_id=?1", [ID], |row| row.get::<_, i64>(0))
}

// 备份名带本次事务的随机部分，只识别固定控制目录中实际发布的旧主目录。
fn backup(home: &Path) -> io::Result<PathBuf> {
    for entry in fs::read_dir(home.join(CONTROL))? {
        let entry = entry?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".ssmt4-backup-") && name.as_encoded_bytes().ends_with(b"-.SSMT4-Linux") {
            return Ok(entry.path());
        }
    }
    Err(io::Error::other("迁移后找不到原主目录备份"))
}

/// 配置与主数据分卷后，用新库的登记删除新卷版本，保留备份库和原包。
#[test]
fn installed_version_reanchors_and_only_uninstalls_from_the_active_volume() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let root = install(home)?;
    // 主数据和配置使用不同目的地，可以识别启动后仍误读原卷数据库的回归。
    let data = home.join("移动后主目录");
    let config = home.join("独立配置目录");
    fs::create_dir(&data)?;
    fs::create_dir(&config)?;
    assert_eq!(count(&root.join("config"))?, 1);
    plan(home, "data", &data)?;
    plan(home, "config", &config)?;
    // set 只登记计划；独立启动才在离线锁下复制、发布并启用新布局。
    assert_eq!(reply(home, &["storage-bootstrap"])?["error"], Value::Null);
    local(home, &data)?;
    assert_eq!(count(&config)?, 1);
    // 通过发布后的登记卸载，原卷备份中的字节和安装表均不受影响。
    assert_eq!(reply(home, &["ui-proton", "remove", ID])?, Value::Null);
    assert!(!data.join(RELATIVE).try_exists()?);
    assert_eq!(count(&config)?, 0);
    let saved = backup(home)?;
    assert!(saved.join(RELATIVE).join("proton").is_file());
    assert_eq!(count(&saved.join("config"))?, 1);
    Ok(())
}

const CUT: &str = "SSMT4_TEST_STORAGE_INSTALLATION_CUT";

unsafe extern "C" fn cut_registration(db: *mut ffi::sqlite3, error: *mut *mut c_char, _: *const ffi::sqlite3_api_routines) -> c_int {
    unsafe {
        cut_write(
            db,
            error,
            c"CREATE TEMP TRIGGER cut_register BEFORE INSERT ON main.managed_installations
                               BEGIN SELECT RAISE(ABORT, 'cut-register'); END",
        )
    }
}

unsafe extern "C" fn cut_removal(db: *mut ffi::sqlite3, error: *mut *mut c_char, _: *const ffi::sqlite3_api_routines) -> c_int {
    unsafe {
        cut_write(
            db,
            error,
            c"CREATE TEMP TRIGGER cut_remove BEFORE DELETE ON main.managed_installations
                               BEGIN SELECT RAISE(ABORT, 'cut-remove'); END",
        )
    }
}

unsafe fn cut_write(db: *mut ffi::sqlite3, error: *mut *mut c_char, sql: &CStr) -> c_int {
    // 只改隔离助手的连接级临时结构；正式原件的启动结构核对与事务授权均照常执行。
    let name = unsafe { ffi::sqlite3_db_filename(db, c"main".as_ptr()) };
    if name.is_null() || !unsafe { CStr::from_ptr(name) }.to_bytes().ends_with(b"/ssmt4.sqlite3") {
        return ffi::SQLITE_OK;
    }
    unsafe { ffi::sqlite3_exec(db, sql.as_ptr(), None, std::ptr::null_mut(), error) }
}

fn installation_cut(action: &str) -> Result<(), Box<dyn std::error::Error>> {
    if action == "local" {
        unsafe { auto_extension::register_auto_extension(cut_registration)? };
        let _lease = ssmt4_linux::storage_session(false)?;
        let mut output = Vec::new();
        ssmt4_linux::proton::ui_legacy_component("proton", &["local".into()], &mut output)?;
        let scan: Value = serde_json::from_slice(&output)?;
        assert!(scan["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("cut-register")), "{scan}");
    } else {
        unsafe { auto_extension::register_auto_extension(cut_removal)? };
        let _lease = ssmt4_linux::storage_session(false)?;
        let error = ssmt4_linux::proton::ui_legacy_component("proton", &["remove".into(), ID.into()], io::sink())
            .expect_err("卸载登记应被 SQLite 拒绝");
        assert!(error.to_string().contains("cut-remove"), "{error}");
    }
    Ok(())
}

fn cut(home: &Path, action: &str) -> io::Result<()> {
    let output = isolated(Command::new(env::current_exe()?), home)
        .args(["--exact", "installations::unresolved_directory_identities_veto_only_data_moves", "--nocapture"])
        .env(CUT, action)
        .output()?;
    assert!(output.status.success(), "{}\n{}", String::from_utf8_lossy(&output.stdout), String::from_utf8_lossy(&output.stderr));
    Ok(())
}

/// 两种意图均只在原卷有效，检查期间不得整理原件或开始写入目标。
#[test]
fn unresolved_directory_identities_veto_only_data_moves() -> Result<(), Box<dyn std::error::Error>> {
    if let Ok(action) = env::var(CUT) {
        return installation_cut(&action);
    }
    let temp = tempfile::tempdir()?;
    let home = temp.path();
    let root = seed(home)?;
    let config = root.join("config");
    let data = home.join("计划中的数据根");
    fs::create_dir(&data)?;
    // 先让真实的小写树搬移，在登记边界拒绝写入；旧卷留有能核对实际 inode 的意图。
    let legacy = root.join("proton").join(ID);
    write_bundle(&legacy)?;
    cut(home, "local")?;
    assert!(!legacy.try_exists()?);
    assert!(root.join(RELATIVE).join("proton").is_file());
    assert_eq!(count(&config)?, 0);
    let journal = root.join("cache/proton-installation.json");
    // 注册失败发生在重命名之后，此时唯一能冻结目录身份的是持久意图。
    intent(&journal, "migrating")?;
    plan(home, "data", &data)?;
    pending(home, &root, &data)?;
    // 单独复制配置库并不改变组件目录 inode；意图仍须保留给原地重放。
    reply(home, &["ui-storage", "cancel"])?;
    let config = home.join("独立配置目录");
    fs::create_dir(&config)?;
    plan(home, "config", &config)?;
    let config_only = reply(home, &["storage-bootstrap"])?;
    assert_eq!(config_only["error"], Value::Null);
    assert_eq!(config_only["active"]["config"].as_str(), config.to_str());
    assert_eq!(config_only["active"]["data"].as_str(), root.to_str());
    intent(&journal, "migrating")?;
    assert_eq!(count(&config)?, 0);
    plan(home, "data", &data)?;
    local(home, &root)?;
    assert_eq!(count(&config)?, 1);
    assert!(!journal.try_exists()?);
    // 真实移除已清理负载，但删除登记被拒。仅凭已安装行不能区分此窗口与健康安装。
    cut(home, "remove")?;
    assert!(!root.join(RELATIVE).try_exists()?);
    assert_eq!(count(&config)?, 1);
    intent(&journal, "removing")?;
    pending(home, &root, &data)?;
    // 用没有故障注入的新助手完成删除重放，再让下次引导迁移。
    reply(home, &["ui-proton", "local"])?;
    assert_eq!(count(&config)?, 0);
    assert!(!journal.try_exists()?);
    let moved = reply(home, &["storage-bootstrap"])?;
    assert_eq!(moved["error"], Value::Null);
    assert_eq!(moved["active"]["data"].as_str(), data.to_str());
    assert_eq!(fs::read_to_string(root.join("logs/custom.log"))?, "日志原件");
    Ok(())
}

// 检查真实切点留下的文件，而非在模拟意图时自行决定原目录的设备号或 inode。
fn intent(path: &Path, state: &str) -> io::Result<()> {
    let saved: Value = serde_json::from_reader(fs::File::open(path)?)?;
    assert_eq!(saved["kind"], "proton");
    assert_eq!(saved["row"]["id"], ID);
    assert_eq!(saved["row"]["state"], state);
    Ok(())
}

// 诊断中带上具体 ID，用户可返回旧卷查询或修复对应安装，而不是盲目重试。
fn pending(home: &Path, old: &Path, destination: &Path) -> io::Result<()> {
    let status = reply(home, &["storage-bootstrap"])?;
    assert_eq!(status["active"]["data"], old.to_str().unwrap());
    assert!(status["error"].as_str().unwrap().contains(ID));
    assert!(fs::read_dir(destination)?.next().is_none());
    Ok(())
}

/// 用同一真实游戏任务检验暂停时阻止数据迁移、完成后改锚，以及原卷备份不变。
#[test]
fn installed_game_reanchors_after_pending_task_settles() -> io::Result<()> {
    // 复用真实游戏下载夹具，避免以数据库造行代替宿主在迁移前后的状态转换。
    let status = Command::new("python3")
        .arg("-B")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures"))
        .args(["game.cases", "relocate", env!("CARGO_BIN_EXE_ssmt4-linux")])
        .status()?;
    assert!(status.success(), "游戏安装根迁移验收失败：{status}");
    Ok(())
}

/// 游戏树是向导可写区域，不能把 SQLite 改到 Prefix 里面。
#[test]
fn game_tree_cannot_be_a_config_destination() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let prefix = root.join("Game/42/Prefix");
    fs::create_dir_all(&prefix)?;
    let rejected = run(home.path(), &["ui-storage", "set", "config", prefix.to_str().unwrap()])?;
    assert!(!rejected.status.success());
    let active = reply(home.path(), &["ui-storage"])?;
    assert_eq!(active["pending"], false);
    assert!(fs::read_dir(prefix)?.next().is_none());
    Ok(())
}
