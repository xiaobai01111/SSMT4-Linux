//! 普通 Core 启动不能消耗损坏主库的事务文件，健康库仍由 SQLite 回放。

use super::{App, TestResult, assert_initialization_failed, assert_launcher_baseline, assert_started, fresh_database};
use anyhow::Context;
use refinery_core::Migration;
use rusqlite::{Connection, OpenFlags, params};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs, io,
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
};

const MODES: [&str; 2] = ["wal", "journal"];
const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/fixtures/database/startup_sidecar.py");

// 子进程异常退出后才启动 Core，保证观测的是没有活跃写者的 SQLite 现场。
fn fixture(app: &App, mode: &str, health: &[&str]) -> TestResult {
    let home = app.dir.path().canonicalize()?;
    let output =
        Command::new("python3").arg(FIXTURE).arg(app.database().canonicalize()?).arg(mode).args(health).env("HOME", home).output()?;
    assert!(output.status.success(), "{mode} {health:?}: {}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
struct FileWitness {
    identity: (u64, u64),
    digest: [u8; 32],
}

fn witness(path: &Path) -> io::Result<FileWitness> {
    // 原名必须继续指向同一个普通文件；不能通过 SQLite 连接观察损坏现场。
    let meta = path.symlink_metadata().map_err(|error| io::Error::new(error.kind(), format!("{}: {error}", path.display())))?;
    assert!(meta.is_file(), "{}", path.display());
    let file = fs::File::open(path)?;
    // 文件内容和身份一起记录，替换成字节相同的库也不算保留原件。
    Ok(FileWitness { identity: (meta.dev(), meta.ino()), digest: digest(file)? })
}

fn digest(mut file: fs::File) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut buffer = [0; 8192];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hash.update(&buffer[..count]);
    }
    Ok(hash.finalize().into())
}

#[test]
fn damaged_main_refuses_startup_without_changing_main_or_durable_log() -> TestResult {
    for mode in MODES {
        let (app, db) = fresh_database()?;
        drop(db);
        // 关闭初始化连接，避免测试进程自己的 WAL 索引掩盖真实启动行为。
        fixture(&app, mode, &["damaged"])?;
        let main = app.database();
        let log = main.with_extension(format!("sqlite3-{mode}"));
        let before = [witness(&main)?, witness(&log)?];
        assert_initialization_failed(app.command().output()?, &["ssmt4.sqlite3"]);
        // SHM 只是可重建的共享索引；主库及记录事务的文件才是用户需要保全的原件。
        assert_eq!(witness(&main)?, before[0], "{mode}: 主库被改动");
        assert_eq!(witness(&log)?, before[1], "{mode}: 事务文件被改动");
    }
    Ok(())
}

#[test]
fn unavailable_private_replay_leaves_healthy_hot_journal_retryable() -> TestResult {
    let (app, db) = fresh_database()?;
    drop(db);
    // TMPDIR 不可用制造暂存失败，不改变主库权限或原事务日志。
    fixture(&app, "journal", &["healthy"])?;
    let main = app.database();
    let log = main.with_extension("sqlite3-journal");
    let original = [witness(&main)?, witness(&log)?];
    let result = app.command().env("TMPDIR", app.dir.path().join("absent")).output()?;
    assert_initialization_failed(result, &["ssmt4.sqlite3"]);
    assert_eq!([witness(&main)?, witness(&log)?], original);
    // 同一现场恢复正常环境后应可回放，不应被第一次失败消费。
    assert_started(app.command().output()?);
    fixture(&app, "journal", &["healthy", "verify"])
}

#[test]
fn healthy_main_replays_sqlite_crash_and_restarts_cleanly() -> TestResult {
    for mode in MODES {
        let (app, db) = fresh_database()?;
        drop(db);
        replay_crash(&app, mode)?;
        // 第二次不再依赖热日志：数据库已经可以正常打开。
        assert_started(app.command().output()?);
    }
    Ok(())
}

fn replay_crash(app: &App, mode: &str) -> TestResult {
    fixture(app, mode, &["healthy"])?;
    assert_started(app.command().output()?);
    fixture(app, mode, &["healthy", "verify"])
}

#[test]
fn supported_older_database_replays_sqlite_crash_and_upgrades() -> TestResult {
    // 用全新库测出当前目标版本，避免旧版夹具依赖写死的最新发行号。
    let (_latest, db) = fresh_database()?;
    let target: i32 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    for mode in MODES {
        let app = App::new()?;
        app.bind_roots()?;
        seed_released_baseline(&app.database())?;
        replay_crash(&app, mode)?;
        let upgraded = Connection::open_with_flags(app.database(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        assert_launcher_baseline(&upgraded)?;
        let version: i32 = upgraded.pragma_query_value(None, "user_version", |row| row.get(0))?;
        assert_eq!(version, target, "{mode}");
    }
    Ok(())
}

#[test]
fn migration_backup_candidates_can_be_independently_verified_but_are_not_automatically_restored() -> TestResult {
    let app = App::new()?;
    app.bind_roots()?;
    let live = app.database();
    seed_released_baseline(&live)?;
    let initial = Connection::open(&live)?;
    initial.execute_batch("INSERT INTO proton_imports VALUES ('/fixture/old')")?;
    drop(initial);
    let v1 = app.dir.path().join("released-v1.sqlite3");
    fs::copy(&live, &v1)?;
    // 第二次迁移使用留出的 V1 原件，不复用已经升级的主库。
    migrate(&app)?;
    let older_points = automatic_points(&app.root)?;
    assert_eq!(older_points.len(), 1);
    let older = older_points.first().expect("缺少迁移器发布的第一份备份");
    let preserved = witness(older)?;

    seed_second_release(&app, &v1, &live)?;
    migrate(&app)?;
    let points = automatic_points(&app.root)?;
    assert_eq!(points.len(), 2);
    assert_eq!(witness(older)?, preserved);
    let newer = points.difference(&older_points).next().expect("缺少迁移器发布的第二份备份");

    // 工具核验的是拷到独立配置中的候选文件，不允许启动自动安装其中任何一份。
    let inspection = App::new()?;
    inspection.bind_roots()?;
    // 用工具支持的活动路径在另一临时 HOME 中单独核验副本，不把候选装回原库位置。
    let checked = inspection.database();
    let verify = || inspection.command().args(["db", "verify"]).output();
    fs::copy(newer, &checked)?;
    let valid = verify()?;
    assert!(valid.status.success() && String::from_utf8_lossy(&valid.stdout).contains("verify: ok (V2)"), "{valid:?}");
    damage(newer, b"damaged newest backup")?;
    fs::copy(newer, &checked)?;
    assert!(!verify()?.status.success());
    // 保存被拒绝的候选现状，后面的真实启动不能顺便清理它。
    let damaged_backup = witness(newer)?;

    damage(&live, b"damaged active database")?;
    let damaged_live = witness(&live)?;
    assert_initialization_failed(app.command().output()?, &["ssmt4.sqlite3"]);
    // 最新备份已坏但较早备份可用；启动仍必须拒绝，而不是回退覆盖用户原库。
    fs::copy(older, &checked)?;
    let valid = verify()?;
    assert!(valid.status.success() && String::from_utf8_lossy(&valid.stdout).contains("verify: ok (V1)"), "{valid:?}");
    let copy = Connection::open_with_flags(&checked, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    assert_eq!(copy.query_row("SELECT path FROM proton_imports", [], |r| r.get::<_, String>(0))?, "/fixture/old");
    assert_eq!(witness(&live)?, damaged_live);
    assert_eq!(witness(newer)?, damaged_backup);
    assert_eq!(witness(older)?, preserved);
    Ok(())
}

fn migrate(app: &App) -> TestResult {
    let output = app.command().args(["db", "migrate"]).output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn seed_second_release(app: &App, v1: &Path, live: &Path) -> TestResult {
    // 两个已发布结构作为迁移起点，不改当前库的版本标记来伪造历史。
    let preserved = fs::rename(live, app.dir.path().join("upgraded-v1.sqlite3"));
    preserved.context("移开第一次升级后的库")?;
    let restored = fs::rename(v1, live);
    restored.context("将 V1 夹具放回活动位置")?;
    let mut v2 = Connection::open(live)?;
    let tx = v2.transaction()?;
    release(&tx, "V2__game_directory_imports.sql", include_str!("../databases/migrations/V2__game_directory_imports.sql"))?;
    tx.execute_batch("UPDATE proton_imports SET path = '/fixture/new'")?;
    commit_release(tx)
}

fn damage(path: &Path, contents: &[u8]) -> TestResult {
    let written = fs::write(path, contents);
    written.with_context(|| format!("破坏测试数据库 {}", path.display()))?;
    Ok(())
}

fn automatic_points(root: &Path) -> io::Result<BTreeSet<PathBuf>> {
    // 只识别已经发布的恢复点，隐藏的暂存目录不属于 CLI 可核验列表。
    let mut points = BTreeSet::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b"ssmt4-before-migration-auto-") {
            points.insert(entry.path().join("ssmt4.sqlite3"));
        }
    }
    Ok(points)
}

fn seed_released_baseline(path: &Path) -> TestResult {
    // 运行已发布基线并写入真实校验和；不能将当前库伪装成低版本。
    const BASELINE: &str = include_str!("../databases/baselines/V1__launcher.sql");
    const NAME: &str = "V1__launcher.sql";
    let mut db = Connection::open(path)?;
    let tx = db.transaction()?;
    tx.execute_batch("CREATE TABLE refinery_schema_history(version INTEGER PRIMARY KEY,name TEXT,applied_on TEXT,checksum TEXT);")?;
    release(&tx, NAME, BASELINE)?;
    commit_release(tx)
}

fn commit_release(tx: rusqlite::Transaction<'_>) -> TestResult {
    // 夹具必须提交后再启动程序，不能在准备进程自己的事务里观察版本。
    let committed = tx.commit();
    committed.context("提交已发布的迁移夹具")?;
    Ok(())
}

fn release(tx: &rusqlite::Transaction<'_>, name: &str, sql: &str) -> TestResult {
    let migration = Migration::unapplied(name, sql)?;
    tx.execute_batch(sql)?;
    // 固定时间仅为了通过真实历史解析；名称、版本和校验和来自发布 SQL。
    let registered = tx.execute(
        "INSERT INTO refinery_schema_history VALUES (?1,?2,'2025-01-01T00:00:00Z',?3)",
        params![migration.version(), migration.name(), migration.checksum().to_string()],
    );
    registered.context("登记夹具迁移历史")?;
    // 只有此事务提交后，版本头与历史才同时进入主库。
    tx.pragma_update(None, "user_version", migration.version())?;
    Ok(())
}
