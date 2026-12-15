//! 成功介质只从持久账本恢复归属；这些用例先真实生成凭据，再清除过程日志。

use super::*;
use crate::server::cache_management::State as CacheState;
use std::{
    fs::FileTimes,
    time::{Duration, UNIX_EPOCH},
};

#[test]
fn archived_media_is_released_with_no_process_files() -> io::Result<()> {
    in_test_home(
        "server::game_install::service::cache_scan::tests::receipts::archived_media_is_released_with_no_process_files",
        release_in_user,
    )
}

fn release_in_user() -> io::Result<()> {
    let dirs = UserDirs::current()?;
    let data = dirs.open_data_dir()?;
    dirs.open_config_dir(&data)?;
    let (wizard, plan, sha) = Wizard::settled(&data)?;
    let cache = dirs.data_dir().join("cache");
    let config = dirs.config_dir().join(DATABASE_FILE);
    let database = register(&config, (&plan, &sha))?;
    archive_wizard(database.read_connection().map_err(io::Error::other)?, &cache, &wizard)?;
    drop(database);
    // 关闭写入夹具的连接；回收必须由真实宿主重新读取账本。
    let found = scan(&cache, &config)?;
    let setup = found.entries.iter().find(|item| item.path.ends_with("setup.exe")).expect("已核验的原始安装器");
    let request = CacheRelease::for_test(&cache, setup, false)?;
    let manager = DownloadManager::new().map_err(io::Error::other)?;
    let games = Service::for_user(&manager)?;
    let release = || release_receipt((&games, &manager), (&cache, &request));
    // 旧流程已退役，持久凭据仍要约束正在执行的独立向导。
    let wizard_lock = installer::cache_lease(&wizard.task, true)?.expect("安装器锁已登记");
    let failed = release().expect_err("向导仍持锁");
    assert_eq!(failed.kind(), io::ErrorKind::WouldBlock);
    assert!(setup.path.is_file());
    drop(wizard_lock);
    reject_malformed_sibling(&config, &setup.path, release)?;
    assert_chunk_shards(&manager, &cache)?;
    assert!(release()?);
    // 同一快照重复提交不再解绑，也不能重新认领已消失的正文。
    assert!(!release()?);
    // 归档删除只触及选中的正文，不改正式安装，也不恢复旧过程日志。
    assert!(descriptor(&wizard.final_root).join(layout::PREFIX).is_dir());
    assert!(!descriptor(&wizard.task).join("plan.json").is_file());
    assert!(!descriptor(&wizard.task).join("deploy.json").is_file());
    assert!(descriptor(&wizard.task).join("installer.lock").is_file());
    Ok(())
}

fn release_receipt((games, manager): (&Service, &DownloadManager), (cache, request): (&Path, &CacheRelease<'_>)) -> io::Result<bool> {
    // 从宿主组、分片租约到叶解绑走生产接口，不用单叶旧接口替代。
    games.with_cache_release_group(cache, request, |proof| {
        let proof = proof.expect("已持久归档的介质");
        proof.lock_members(manager, std::slice::from_ref(request), |locked| {
            let removed = locked.pin_leaf(0, |fresh, parent, file| request.unlink(fresh, parent, file))?;
            Ok(removed.unwrap_or(false))
        })
    })
}

fn reject_malformed_sibling(config: &Path, selected: &Path, release: impl Fn() -> io::Result<bool>) -> io::Result<()> {
    let db = Connection::open(config).map_err(io::Error::other)?;
    // 即使原选择完好，快照之后新增的兄弟凭据也必须整组复核。
    // 坏行复制了正常凭据的身份字段，只改变原相对路径。
    let inserted = db.execute(
        "INSERT INTO game_media_receipts SELECT job_id,'../other',member_id,base_identity,
            parent_identity,device,inode,byte_length,modified_seconds,modified_nanos,setup_sha256
         FROM game_media_receipts WHERE job_id=?1 AND path='installer-media/setup.exe'",
        [ID],
    );
    assert_eq!(inserted.map_err(io::Error::other)?, 1);
    assert!(release().is_err());
    assert!(selected.is_file());
    // 剔除注入的坏行，随后用相同选择验证一次真正解绑。
    let deleted = db.execute("DELETE FROM game_media_receipts WHERE job_id=?1 AND path='../other'", [ID]);
    assert_eq!(deleted.map_err(io::Error::other)?, 1);
    Ok(())
}

fn assert_chunk_shards(manager: &DownloadManager, cache: &Path) -> io::Result<()> {
    // 重复子锁只获取一次，两个不同分片都要持有到解绑回调完成。
    let members = [Ok(ID + 1), Ok(ID + 2), Ok(ID + 1)];
    // 重新争锁应在执行回调前失败，不能只检查锁文件是否存在。
    let assert_locked = |id| {
        let busy = manager.with_cache_transfer(cache, id, || Ok(())).expect_err("分片仍由本轮清理持有");
        assert_eq!(busy.kind(), io::ErrorKind::WouldBlock);
    };
    manager.with_cache_transfers(cache, members.into_iter(), || {
        [ID + 1, ID + 2].into_iter().for_each(assert_locked);
        Ok(())
    })
}

fn archive_wizard(db: &Connection, cache: &Path, wizard: &Wizard) -> io::Result<()> {
    // 将结算与 mtime 固定在同一时点，方便分别验证时钟边界和重放行为。
    let task = &wizard.task;
    let record: Record = task_cache::load(task, "game.json".as_ref())?.ok_or_else(invalid)?;
    let clock = UNIX_EPOCH + Duration::from_secs(10);
    let setup = descriptor(&wizard.unpacked).join("setup.exe");
    // 真实安装媒体仍使用文件 mtime；不能只伪造数据库时间通过保留期边界。
    let image = File::open(&setup)?;
    image.set_times(FileTimes::new().set_modified(clock))?;
    task_record::save(db, (ID, task), &record)?;
    let sql = "UPDATE download_tasks SET updated_ns=10000000000 WHERE job_id=?1 AND kind='game'";
    let updated = db.execute(sql, [ID]).map_err(io::Error::other)?;
    assert_eq!(updated, 1);
    snapshot(db, cache, (&record, clock))?;
    // 模拟已完成的退役，再从同一个持久结果盘点，确保不误用旧日志。
    for name in ["game.json", "plan.json", "deploy.json", "installer-media.json"] {
        task_cache::remove_at(task, name)?;
    }
    // 二次进入不能再读旧日志，也不能改掉第一次捕获的保留期。
    snapshot(db, cache, (&record, clock + Duration::from_secs(1000)))
}

#[test]
fn durable_receipt_keeps_retention_and_rejects_same_name_replacement() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let root = File::open(data.path())?;
    let (wizard, plan, sha) = Wizard::settled(&root)?;
    let cache = data.path().join("cache");
    let config = data.path().join("config.sqlite");
    let database = register(&config, (&plan, &sha))?;
    archive_wizard(database.read_connection().map_err(io::Error::other)?, &cache, &wizard)?;
    // 同一物件在边界时只能手动选；跨过边界才交给后台清理。
    let out = scan(&cache, &config)?;
    let setup = out.entries.iter().find(|entry| entry.path.ends_with("setup.exe")).expect("持久凭据确认的安装器");
    let retention = Duration::from_secs(30);
    let end = UNIX_EPOCH + Duration::from_secs(10);
    let state = |now| setup.claim.usage.state(setup.stamp.modified, now, retention);
    assert_eq!(state(end + retention), CacheState::Retained);
    assert_eq!(state(end + retention + Duration::from_secs(1)), CacheState::Safe);
    // 即使同名同内容，也必须是取证时确认过的原 inode。
    let original = setup.path.with_extension("bak");
    let moved = fs::rename(&setup.path, &original);
    moved?;
    let copied = fs::copy(&original, &setup.path)?;
    let original_len = fs::metadata(&original)?.len();
    assert_eq!(copied, original_len);
    // 失败不能留下可以被界面选中或被定时器回收的半份盘点。
    let mut replaced = Inventory::with_database(reader(&config)?);
    assert!(cache_scan(&cache, ID, &mut replaced).is_err());
    assert!(replaced.entries.iter().all(|item| !matches!(item.claim.usage, Usage::Released(_))));
    // 隔离恢复会改动 ctime；原物归还后可以重新盘点，而不是永远留作未知。
    fs::remove_file(&setup.path)?;
    let restore = fs::rename(original, &setup.path);
    restore?;
    let restored = scan(&cache, &config)?;
    assert!(restored.entries.iter().any(|item| { item.path == setup.path && matches!(item.claim.usage, Usage::Released(_)) }));
    // 意外残留的共享分块检查点继续保护整个任务，即使原部署日志已经清除。
    let db = database.read_connection().map_err(io::Error::other)?;
    let inserted = db.execute("INSERT INTO sophon_candidates(job_id,plan_sha,directory) VALUES(?1,?2,zeroblob(16))", params![ID, sha]);
    assert_eq!(inserted.map_err(io::Error::other)?, 1);
    let held = scan(&cache, &config)?;
    assert!(held.entries.iter().any(|item| { item.path == setup.path && item.claim.usage == Usage::RecoveryRequired }));
    Ok(())
}
