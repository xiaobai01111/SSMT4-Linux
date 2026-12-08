//! 用生产初始化写入的候选验证两个提交之间及之后的盘点行为。

use super::super::{
    bootstrap,
    bootstrap_receipt::{self, Receipt},
    tests::plan,
};
use super::{recovery::DIRECTORIES, *};
use crate::server::{
    cache_management::{Release, State, in_test_home},
    config::{Config, DATABASE_FILE},
    database::{self, Database},
    filesystem::{UserDirs, open_child, open_existing},
};
use std::{
    fs,
    time::{Duration, SystemTime},
};

struct Fixture {
    // 临时配置库和资源目录与宿主分离；展开的路径保留正常目录结构。
    data: tempfile::TempDir,
    cache: PathBuf,
    state: PathBuf,
}

impl Fixture {
    fn new() -> io::Result<Self> {
        // 业务入口会创建缓存。本夹具只准备父目录，候选和回执由原路径写出。
        let (data, _) = super::super::tests::installation()?;
        let cache = data.path().join("cache");
        let state = data.path().join("state.sqlite3");
        fs::create_dir_all(cache.join("resource"))?;
        Ok(Self { data, cache, state })
    }

    fn disk(&self) -> io::Result<Disk> {
        // 使用生产资源根和缓存双锁，测试能够真实区分占用与解锁。
        Disk::lock(open_existing(&self.data.path().join("resource"))?, open_existing(&self.cache.join("resource"))?)
    }

    fn database(&self) -> io::Result<Database> {
        // 用原迁移器而非单独造表，确保初始阶段与生产一致。
        Database::open_at(&self.state).map_err(io::Error::other)
    }

    fn scan(&self) -> io::Result<Inventory> {
        // 盘点另开连接，不能从测试持有的对象直接得知未提交的阶段。
        let connection = rusqlite::Connection::open(&self.state).map_err(io::Error::other)?;
        let mut found = Inventory::with_database(connection);
        cache_scan(&self.cache, &mut found)?;
        Ok(found)
    }

    fn path(&self, name: &str) -> PathBuf {
        self.cache.join("resource").join(name)
    }
}

fn usage(out: &Inventory, name: &str) -> Usage {
    // 状态必须来自资源来源，未知兜底产生的同名项不能使断言通过。
    let entry = out.entries.iter().find(|row| row.path.file_name() == Some(OsStr::new(name))).expect("盘点应有已知资源");
    assert_eq!(entry.claim.owner.source, Source::ResourceUpdater);
    entry.claim.usage
}

#[test]
fn ready_before_receipt_clock_is_manual_only_and_can_resume_cleanup() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (disk, mut db) = (fx.disk()?, fx.database()?);
    let pending = plan(&disk, &mut db)?;
    drop(disk);
    // initializing 表示再次进入仍需两份候选，即使索引已经保存在别处。
    let staged = fx.scan()?;
    assert_eq!(usage(&staged, bootstrap_receipt::NAMES[0]), Usage::RecoveryRequired);
    let disk = fx.disk()?;
    // 模拟在 SQLite ready 提交后、生产者来得及补写释放时刻之前退出。
    bootstrap::publish_initialization(&disk, &mut db, &pending)?;
    drop(disk);
    let ready = fx.scan()?;
    for name in bootstrap_receipt::NAMES {
        assert_eq!(usage(&ready, name), Usage::Released(None));
    }
    assert_eq!(usage(&ready, bootstrap_receipt::NAME), Usage::InUse);
    // 原业务重开能清理已证明的残留，而且可以在缺失时钟的窗口重试。
    bootstrap::initialize(&fx.disk()?, &mut db, Path::new("unused-bundle"))?;
    assert!(fx.scan()?.entries.is_empty());
    Ok(())
}

#[test]
fn released_receipt_rejects_identical_bytes_under_a_new_inode() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (disk, mut db) = (fx.disk()?, fx.database()?);
    let pending = plan(&disk, &mut db)?;
    bootstrap::publish_initialization(&disk, &mut db, &pending)?;
    Receipt::load(&disk.cache()?)?.expect("已记录原候选").mark_ready(&disk, &pending)?;
    drop(disk);
    let [index, package] = bootstrap_receipt::NAMES;
    let before = fx.scan()?;
    let settled = usage(&before, index);
    // 生产端只在 ready 提交后写时间，刚完成的缓存还在保留期内。
    assert!(matches!(settled, Usage::Released(Some(_))));
    assert_eq!(settled.state(SystemTime::now(), SystemTime::now(), Duration::from_secs(1)), State::Retained);
    // 保持原件在磁盘上，确保同字节的替换物无法复用旧 inode 号。
    let moved = fs::rename(fx.path(index), fx.data.path().join("detached"));
    moved?;
    fixture(fx.path(index), &pending[0].bytes)?;
    let after = fx.scan()?;
    assert_eq!(usage(&after, index), Usage::Unknown);
    assert_eq!(usage(&after, package), settled);
    // 原业务只回收同代账本候选，最终保留替换物及回执。
    bootstrap::initialize(&fx.disk()?, &mut db, Path::new("unused-bundle"))?;
    assert!(fx.path(index).is_file() && !fx.path(package).exists());
    assert!(fx.path(bootstrap_receipt::NAME).is_file());
    Ok(())
}

#[test]
fn busy_resource_and_legacy_ready_candidates_are_kept() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (disk, mut db) = (fx.disk()?, fx.database()?);
    let pending = plan(&disk, &mut db)?;
    bootstrap::publish_initialization(&disk, &mut db, &pending)?;
    let active = fx.scan()?;
    // SQLite 已结算，但业务目录仍被另一个真实句柄锁定。
    assert_eq!(usage(&active, bootstrap_receipt::NAMES[0]), Usage::InUse);
    assert!(active.issues.iter().any(|issue| issue.contains("业务锁忙")));
    drop(disk);
    // 旧版 ready 情形只有同名正文，正常打开不能将它当作最新生产者写入的对象。
    fs::remove_file(fx.path(bootstrap_receipt::NAME))?;
    assert_eq!(usage(&fx.scan()?, bootstrap_receipt::NAMES[0]), Usage::Unknown);
    bootstrap::initialize(&fx.disk()?, &mut db, Path::new("unused-bundle"))?;
    assert!(fx.path(bootstrap_receipt::NAMES[0]).exists());
    Ok(())
}

#[test]
fn game_and_restore_markers_keep_only_known_trees_and_block_release() -> io::Result<()> {
    let fx = Fixture::new()?;
    let (disk, mut db) = (fx.disk()?, fx.database()?);
    let pending = plan(&disk, &mut db)?;
    bootstrap::publish_initialization(&disk, &mut db, &pending)?;
    for (name, _) in DIRECTORIES {
        // 损坏的保留目录仍阻止释放，伪造目的地无法认领恢复包成员。
        fs::create_dir(fx.path(name))?;
        fixture(fx.path(name).join("destination"), b"fixture")?;
    }
    restore_claim(&fx, &disk)?;
    fixture(fx.path(cache::PUBLICATION), b"journal")?;
    drop(disk);
    let found = fx.scan()?;
    for name in [
        cache::GAME_STAGE,
        cache::GAME_READY,
        cache::GAME_DONE,
        cache::RESTORE,
        cache::PUBLICATION,
        bootstrap_receipt::NAMES[1],
        "staged_file",
    ] {
        assert_eq!(usage(&found, name), Usage::RecoveryRequired);
    }
    assert!(found.entries.iter().all(|row| !row.path.starts_with(fx.data.path().join("resource"))));
    assert!(!found.entries.iter().any(|row| row.path.ends_with("unclaimed")));
    // 只读盘点不能消费发布记录或完成任何恢复步骤。
    assert!(fx.path(cache::RESTORE).exists() && fx.path(cache::PUBLICATION).exists());
    Ok(())
}

fn restore_claim(fx: &Fixture, disk: &Disk) -> io::Result<()> {
    let record = disk.cache()?;
    let mut owners = Vec::new();
    // 三个目录同前缀，只有租约记录的两个 inode 属于恢复任务。
    for suffix in ["abcdefghijklmnop", "qrstuvwxyz012345", "67890123456789ab"] {
        let name = format!(".resource-restore-{suffix}");
        let file = open_child(&record, Path::new(&name))?;
        let info = file.metadata()?;
        owners.push(serde_json::json!({"name": name, "device": info.dev(), "inode": info.ino()}));
    }
    let marker = serde_json::json!({"tree": owners[0], "scratch": owners[1]});
    fixture(fx.path(cache::RESTORE), serde_json::to_vec(&marker)?)?;
    fixture(fx.path(".resource-restore-abcdefghijklmnop/staged_file"), b"owned")?;
    fixture(fx.path(".resource-restore-67890123456789ab/unclaimed"), b"unknown")
}

fn fixture(path: PathBuf, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    // 写夹具失败保留目标名，便于识别测试准备阶段。
    let written = fs::write(&path, bytes);
    written.map_err(|error| io::Error::other(format!("写入夹具 {}：{error}", path.display())))
}

#[test]
fn cleanup_respects_resource_lease_and_new_recovery_references() -> io::Result<()> {
    in_test_home(
        "server::resource_updater::cache_scan::tests::cleanup_respects_resource_lease_and_new_recovery_references",
        release_in_user,
    )
}

fn release_in_user() -> io::Result<()> {
    // 在原始初始化流程的 ready 提交后停住，只留下真实可识别的候选。
    let dirs = UserDirs::current()?;
    let cache = dirs.data_dir().join("cache");
    let mut db = database::for_user()?;
    seed_ready(&mut db)?;
    let connection = rusqlite::Connection::open(dirs.config_dir().join(DATABASE_FILE)).map_err(io::Error::other)?;
    let mut found = Inventory::with_database(connection);
    cache_scan(&cache, &mut found)?;
    // 保存卸锁前后的同一选择，重判依赖当前业务状态而非 UI 再扫描。
    let candidate = found.entries.iter().find(|item| item.path.ends_with(bootstrap_receipt::NAMES[0])).expect("已释放的初始化候选");
    let request = Release::for_test(&cache, candidate, true)?;
    let disk = Disk::current(Config::for_user()?)?;
    let blocked = cache_release(&cache, &request).expect_err("资源锁仍被业务持有");
    assert_eq!(blocked.kind(), io::ErrorKind::WouldBlock);
    drop(disk);
    // 盘点之后才创建恢复标记。清理必须按新的引用状态保留原文件。
    let recovery = cache.join("resource").join(cache::PUBLICATION);
    fixture(recovery.clone(), b"pending publication")?;
    assert!(cache_release(&cache, &request).is_err());
    assert!(candidate.path.is_file());
    fs::remove_file(recovery)?;
    assert!(cache_release(&cache, &request)?);
    // 已合法清理后重放同一请求得到缺失结果，不能顺带移除同目录另一份候选。
    assert!(!cache_release(&cache, &request)?);
    // 原活动索引和支撑另一份候选的回执仍在各自位置。
    assert!(dirs.data_dir().join("resource/resource/sources.toml").is_file());
    assert!(cache.join("resource").join(bootstrap_receipt::NAME).is_file());
    Ok(())
}

fn seed_ready(db: &mut Database) -> io::Result<()> {
    let disk = Disk::current(Config::for_user()?)?;
    let pending = plan(&disk, db)?;
    bootstrap::publish_initialization(&disk, db, &pending)?;
    // 测试专门保留最后两次解绑前的状态，生产回执记录实际的结算时间。
    Receipt::load(&disk.cache()?)?.expect("初始化凭据已存在").mark_ready(&disk, &pending)
}
