//! 自动启动在资源和恢复区双锁中复用原有的本地对账。就绪候选保留供容量盘点。
//! 路径和配置只取已发布的布局。未迁移的业务库交由原启动入口准备。

use super::{Area, ROOT_UNKNOWN};
use crate::server::{
    config::{DATABASE_FILE, check_storage_database},
    database::Database,
    filesystem::{UserDirs, open_existing},
    resource_updater::{Games, Store, bootstrap},
};
use rusqlite::{Error, ErrorCode};
use rustix::fs::{AtFlags, FileType, fstat, statat};
use std::{error::Error as StdError, fs::File, io, path::Path};

pub(crate) fn cache_recovery_ready() -> io::Result<bool> {
    if crate::development_resources().is_some() {
        // 开发桌面不回放活动资源；不能据此授权自动清理旧恢复记录。
        return Ok(false);
    }
    // 调用方已经持有活动布局租约。忙碌的业务锁不会阻塞套接字或缓存工作线程。
    match probe() {
        Err(error) if busy(&error) => Ok(false),
        result => result,
    }
}

fn probe() -> io::Result<bool> {
    let dirs = UserDirs::current()?;
    let located = Area::locate(&dirs.data_dir().join("cache"));
    let area = located.map_err(unavailable)?.ok_or_else(|| missing("资源恢复区缺失"))?;
    // 与业务一致先借活动资源根，再借恢复区。第二把锁忙时第一把一并释放。
    let Some(disk) = area.lease().map_err(unavailable)? else {
        return Ok(false);
    };
    // 等到取得实际业务锁才读 SQLite 阶段。打开数据库时不创建库或迁移历史。
    area.named(Some(&disk))?;
    let mut db = active_database(&dirs.config_dir())?;
    let (ledger, games) = bootstrap::resume_existing(&disk, &mut db)?.ok_or_else(|| missing("活动资源目录缺失或尚未就绪"))?;
    // 若是原树放回，接管步骤必须同步活动资源名所在的真实父目录。
    let disk = disk.with_data(area.data.try_clone()?, None);
    let mut store = Store { disk, db, ledger, games };
    store.recover_pending_games()?;
    if matches!(store.games, Games::Seed) {
        // 只处理账本明确标出的首次游戏播种中断。模板读取与原启动相同，完全离线。
        store.initialize_games()?;
    }
    // 即使对账返回成功，也须重查活动名字，防止期间整树被换下而将旧树报告为就绪。
    area.named(Some(&store.disk))?;
    Ok(true)
}

fn active_database(path: &Path) -> io::Result<Database> {
    let directory = open_existing(path).map_err(unavailable)?;
    check_storage_database(&directory)?;
    let before = database_identity(&directory)?;
    // SQLite 必须从真实名称定位同目录 WAL。用 stat 固定身份，避免额外打开后关闭文件影响进程锁。
    let db = Database::open_recovery_at(&path.join(DATABASE_FILE)).map_err(io::Error::other)?;
    let held = fstat(&directory)?;
    let current = open_existing(path)?;
    let named = fstat(&current)?;
    // 返回连接前同时比较配置父目录和 SQLite 主文件，覆盖两种可能的路径改绑。
    if (held.st_dev, held.st_ino) != (named.st_dev, named.st_ino) || before != database_identity(&current)? {
        return Err(io::Error::other("核对期间活动资源数据库位置发生变化"));
    }
    Ok(db)
}

fn database_identity(directory: &File) -> io::Result<(u64, u64)> {
    // 路径存在也可能是 FIFO、设备或链接，它们都不属于活动 SQLite。
    let entry = statat(directory, DATABASE_FILE, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(entry.st_mode) != FileType::RegularFile {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "资源业务数据库不是普通文件"));
    }
    Ok((entry.st_dev, entry.st_ino))
}

fn missing(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::NotFound, reason)
}

fn unavailable(error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{ROOT_UNKNOWN}：{error}"))
}

fn busy(error: &io::Error) -> bool {
    // SQLite 有自己的瞬时锁错误。保留真正的格式、介质和权限异常给后台状态。
    if error.kind() == io::ErrorKind::WouldBlock {
        return true;
    }
    let cause = error.get_ref().map(|cause| cause as &(dyn StdError + 'static));
    std::iter::successors(cause, |&cause| cause.source()).any(|cause| {
        cause
            .downcast_ref::<Error>()
            .and_then(Error::sqlite_error_code)
            .is_some_and(|code| matches!(code, ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::{
        cache_management::in_test_home,
        config::Config,
        resource_updater::{
            bootstrap::{Phase, complete_seeding},
            bootstrap_receipt::{NAME, NAMES, Receipt},
            disk::Disk,
            journal,
            ledger::Ledger,
            manifest::{INDEX, PACKAGE, header_version},
            recovery::probe,
            tests::{open_user_fixture, plan},
        },
        resource_version::ResourceVersion::SemVer,
    };
    use std::{fs, path::PathBuf};

    fn fixture() -> io::Result<(Disk, Database)> {
        // 只让原业务创建活动目录和迁移库，门禁与空或未初始化的状态保持可区分。
        let config = Config::for_user()?;
        let db = Database::open_at(&config.directory().join(DATABASE_FILE)).map_err(io::Error::other)?;
        Ok((Disk::current(config)?, db))
    }

    fn cache() -> io::Result<PathBuf> {
        Ok(UserDirs::current()?.data_dir().join("cache/resource"))
    }

    #[test]
    fn waits_for_both_locks_and_preserves_released_bootstrap() -> io::Result<()> {
        in_test_home("server::resource_updater::cache_scan::startup::tests::waits_for_both_locks_and_preserves_released_bootstrap", || {
            let (disk, mut db) = fixture()?;
            let pending = plan(&disk, &mut db)?;
            bootstrap::publish_initialization(&disk, &mut db, &pending)?;
            complete_seeding(&mut db)?;
            Receipt::load(&disk.cache()?)?.expect("实际初始化回执").mark_ready(&disk, &pending)?;
            // 当前实例持有真实 flock。第一次双锁冲突后，再单独让恢复区繁忙。
            assert!(!cache_recovery_ready()?);
            drop(disk);
            let records = cache()?;
            let held = open_existing(&records)?;
            held.lock()?;
            assert!(!cache_recovery_ready()?);
            drop(held);
            // 独立连接持 SQLite 独占锁时也按暂时待就绪处理，不进入默认五秒等待。
            let sql = db.connection().map_err(io::Error::other)?;
            sql.execute_batch("BEGIN EXCLUSIVE").map_err(io::Error::other)?;
            assert!(!cache_recovery_ready()?);
            sql.execute_batch("ROLLBACK").map_err(io::Error::other)?;
            assert!(cache_recovery_ready()?);
            // 两份原候选和回执都留给容量策略，即使反复检查已就绪也不能消费。
            for name in NAMES.into_iter().chain([NAME]) {
                assert!(records.join(name).is_file(), "{name}");
            }
            assert!(cache_recovery_ready()?);
            assert!(records.join(NAME).is_file());
            Ok(())
        })
    }

    #[test]
    fn resumes_registered_initialization_but_never_bootstraps_an_empty_database() -> io::Result<()> {
        in_test_home(
            "server::resource_updater::cache_scan::startup::tests::resumes_registered_initialization_but_never_bootstraps_an_empty_database",
            || {
                let (disk, mut db) = fixture()?;
                drop(disk);
                // 迁移器已经创建了表，但缺少初始化标志仍不能依赖分发内容。
                let error = cache_recovery_ready().expect_err("空表不是完成恢复");
                assert!(error.to_string().contains("首次初始化"));
                let disk = Disk::current(Config::for_user()?)?;
                assert!(disk.is_empty()?);
                plan(&disk, &mut db)?;
                assert!(disk.read_bytes(PACKAGE)?.is_none());
                // 持久的 initializing 是原业务继续发布的依据，随后仍要完成本地游戏登记。
                drop(disk);
                assert!(cache_recovery_ready()?);
                assert!(matches!(bootstrap::phase(db.read_connection().map_err(io::Error::other)?)?, Phase::Ready(false)));
                assert!(!cache()?.join(NAMES[0]).exists());
                Ok(())
            },
        )
    }

    #[test]
    fn resumes_interrupted_publication_and_reports_bad_resource() -> io::Result<()> {
        in_test_home(
            "server::resource_updater::cache_scan::startup::tests::resumes_interrupted_publication_and_reports_bad_resource",
            replay,
        )
    }

    fn replay() -> io::Result<()> {
        let mut store = open_user_fixture()?;
        store.initialize_games()?;
        let index = store.contents(INDEX)?;
        let old = header_version(&index)?;
        let new = SemVer([1, 0, 0]);
        // 除版本外复用原来所有配置，防止夹具绕开索引的正式格式校验。
        let updated =
            String::from_utf8(index).map_err(io::Error::other)?.replacen(&format!("version = {old}"), &format!("version = \"{new}\""), 1);
        // 正式发布已经将索引改名，随后故障使账本和恢复日志留在原持久阶段。
        probe::fail_once(probe::MANIFEST, rustix::io::Errno::IO);
        assert!(journal::publish(&mut store, INDEX, (updated.as_bytes(), new)).is_err());
        assert!(journal::exists(&store.disk)?);
        assert_eq!(store.ledger.version(INDEX)?, Some(old));
        drop(store);
        assert!(cache_recovery_ready()?);
        // 直接从活动目录读取新账本。普通 Store 读取入口本身就会恢复，不能用于这个断言。
        let live = UserDirs::current()?.data_dir().join("resource");
        let package = fs::read(live.join(PACKAGE))?;
        assert_eq!(Ledger::from_bytes(&package)?.version(INDEX)?, Some(new));
        assert!(!cache()?.join("publication.json").exists());
        // 损坏的活动账本仍报告真实原因，不能从原下载或候选静默补出一个替代文件。
        super::super::super::recovery::tests::write_sample(&live.join(PACKAGE), b"broken")?;
        assert!(cache_recovery_ready().is_err());
        // 持久 ready 标志仍在。仅缺这一个文件也必须保留可诊断的错误。
        fs::remove_file(live.join(PACKAGE))?;
        let error = cache_recovery_ready().expect_err("已登记的主账本消失");
        assert!(error.to_string().contains("package.toml"));
        Ok(())
    }
}
