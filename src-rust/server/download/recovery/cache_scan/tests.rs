use super::*;
use crate::server::{
    cache_management::{Release, in_test_home},
    download::{
        DownloadManager, DownloadSpec,
        recovery::{Block, Generation, RangeLayout, TransferJournal, reconcile_tests::Fixture},
        storage::Target,
    },
    filesystem::user_home,
};
use std::fs;

fn root(fixture: &Fixture) -> PathBuf {
    fixture.root.path().join("cache")
}

fn inventory(fixture: &Fixture) -> io::Result<Inventory> {
    let mut out = Inventory::default();
    cache_scan(&root(fixture), fixture.key.task.0, &mut out)?;
    Ok(out)
}

// 用真实持久化接口登记布局和回执，
// 测试无需模拟下载网络或伪造正确的日志。
fn checkpoint(fixture: &Fixture) -> io::Result<()> {
    checkpoint_at(&fixture.database, fixture.key, &fixture.stage)
}

fn checkpoint_at(database: &TransferJournal, key: Generation, stage: &Stage) -> io::Result<()> {
    let layout = RangeLayout {
        source_index: 0,
        final_url: "https://example.test/archive".into(),
        strong_etag: Some("\"fixture\"".into()),
        length: 4,
        chunk_size: 4,
    };
    database.begin_ranges(key, (&layout, None))?;
    database.checkpoint(key, stage.file(), Block { offset: 0, bytes: b"body" })?;
    Ok(())
}

#[test]
fn locked_release_keeps_checkpoint_dependencies_and_user_target() -> io::Result<()> {
    in_test_home(
        "server::download::recovery::cache_scan::tests::locked_release_keeps_checkpoint_dependencies_and_user_target",
        release_in_user,
    )
}

fn release_in_user() -> io::Result<()> {
    let cache = cache::root()?;
    let target = user_home()?.join("target.bin");
    let id = cancelled_transfer(&cache, &target)?;
    let manager = DownloadManager::new().map_err(io::Error::other)?;
    let mut found = Inventory::default();
    cache_scan(&cache, id, &mut found)?;
    // 保留同一轮快照确认结果，模拟批量清理途中物理文件依次消失。
    let layout = selection(&cache, &found, "layout-1.json")?;
    let block = selection(&cache, &found, "block-1-0.json")?;
    let data = selection(&cache, &found, "data")?;
    // 直接占用生产日志分片，验证退出前清理不能绕过正在执行的下载业务。
    manager.with_cache_transfer(&cache, id, || {
        let error = cache_release(&manager, &cache, &data).expect_err("持锁时不能清理");
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        Ok(())
    })?;
    assert!(cache_release(&manager, &cache, &layout).is_err());
    // 同代块先解绑，布局随后可用原快照重新查验；
    // 再次选择已缺失块幂等返回。
    assert!(cache_release(&manager, &cache, &block)?);
    assert!(!cache_release(&manager, &cache, &block)?);
    assert!(cache_release(&manager, &cache, &layout)?);
    assert!(cache_release(&manager, &cache, &data)?);
    assert_eq!(fs::read_to_string(target)?, "用户正文");
    assert!(found.entries.iter().filter(|entry| entry.claim.usage == Usage::InUse).all(|entry| entry.path.exists()));
    Ok(())
}

fn cancelled_transfer(cache: &Path, path: &Path) -> io::Result<i64> {
    let (database, target) = (TransferJournal::new(cache.to_owned()), Target::anchor(path)?);
    let (key, stage) = partial_transfer(&database, &target)?;
    checkpoint_at(&database, key, &stage)?;
    database.release(key, Phase::Cancelled)?;
    // 取消之后最终名称归用户。外部暂存清理只接触自己登记的随机目录。
    let kept = fs::write(path, "用户正文");
    kept?;
    Ok(key.task.0)
}

fn partial_transfer(database: &TransferJournal, target: &Target) -> io::Result<(Generation, Stage)> {
    // 先登记真实私有正文，随后才允许为它创建分块回执。
    let task = database.reserve(target, &DownloadSpec::new("https://example.test/archive", target.path()), None)?;
    let stage = Stage::allocate(target)?;
    let key = database.register_stage(Generation::initial(task), &stage)?;
    stage.write_at(0, b"body")?;
    Ok((key, stage))
}

fn selection<'a>(cache: &Path, from: &'a Inventory, name: &str) -> io::Result<Release<'a>> {
    // 执行器使用真实盘点凭据。
    // 测试只允许缩短保留期，不凭路径构造授权。
    let entry = from.entries.iter().find(|entry| entry.path.ends_with(name)).expect("存在已核验的候选");
    Release::for_test(cache, entry, true)
}

#[test]
fn terminal_download_releases_only_the_owned_temporary_payload_and_checkpoint() -> io::Result<()> {
    let fixture = Fixture::new()?;
    checkpoint(&fixture)?;
    fixture.database.release(fixture.key, Phase::Cancelled)?;
    // 用户在取消后可以自行占用原目标，
    // 盘点只从已登记的暂存名读取元数据。
    let write_user_target = fs::write(fixture.target.path(), "用户正文");
    write_user_target?;
    let original = fs::read(fixture.staged())?;

    let out = inventory(&fixture)?;
    let released = out.entries.iter().filter(|entry| matches!(entry.claim.usage, Usage::Released(Some(_))));
    let names: Vec<_> = released.filter_map(|entry| entry.path.file_name()?.to_str()).collect();
    assert_eq!(names, ["layout-1.json", "block-1-0.json", "data"]);
    // transfer、request 和当前代 retry 保留重启历史及验证上下文。
    assert_eq!(out.entries.iter().filter(|entry| entry.claim.usage == Usage::InUse).count(), 3);
    let staged = fs::read(fixture.staged())?;
    // 盘点前后的正文一致，证明过程没有借用恢复中的写入路径。
    assert_eq!(staged, original);
    assert_eq!(fs::read_to_string(fixture.target.path())?, "用户正文");
    Ok(())
}

#[test]
fn publishing_and_rebound_objects_never_offer_cleanup() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.recorded_publication()?;
    // 发布意图只经过扫描，不能因此引起原子改名或恢复结算。
    let out = inventory(&fixture)?;
    assert!(out.entries.iter().all(|entry| entry.claim.usage == Usage::RecoveryRequired));
    assert!(out.entries.iter().any(|entry| entry.path == fixture.staged()));
    assert!(!fixture.target.path().exists());

    // 用新 inode 替换正文，原描述符仍在夹具中，
    // 保证不会因 inode 复用误通过。
    let swap = fs::rename(fixture.staged(), fixture.staged().with_file_name("original"));
    swap?;
    let write_replacement = fs::write(fixture.staged(), b"replacement");
    write_replacement?;
    assert!(inventory(&fixture).is_err());
    assert!(fixture.staged().exists());
    Ok(())
}

#[test]
fn corrupt_checkpoint_does_not_release_other_files_in_its_task() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let dir = cache::task_dir(&root(&fixture), fixture.key.task.0)?;
    // 只有名字、没有对应布局的回执不能授权清理。
    let write_unowned_row = fs::write(dir.join("block-1-0.json"), b"{}");
    write_unowned_row?;
    fixture.database.release(fixture.key, Phase::Failed)?;
    let mut out = Inventory::default();
    let error = cache_scan(&root(&fixture), fixture.key.task.0, &mut out).expect_err("缺少当前代布局须报告恢复问题");
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    assert!(out.entries.iter().all(|entry| entry.claim.usage == Usage::RecoveryRequired));
    assert!(fixture.staged().exists());
    Ok(())
}

#[test]
fn verified_older_checkpoints_are_counted_without_claiming_the_previous_payload() -> io::Result<()> {
    let fixture = Fixture::new()?;
    checkpoint(&fixture)?;
    let current = Stage::allocate(&fixture.target)?;
    let key = fixture.database.register_stage(fixture.key, &current)?;
    fixture.database.release(key, Phase::Cancelled)?;
    let dir = cache::task_dir(&root(&fixture), fixture.key.task.0)?;
    // 同代回执改名为不匹配的偏移，
    // 比仅检查名称前缀更接近实际误认风险。
    let unrelated = dir.join("block-1-4.json");
    fs::copy(dir.join("block-1-0.json"), &unrelated)?;

    let out = inventory(&fixture)?;
    for name in ["layout-1.json", "block-1-0.json"] {
        assert!(out.entries.iter().any(|entry| entry.path == dir.join(name) && matches!(entry.claim.usage, Usage::Released(Some(_)))));
    }
    // 旧正文没有留存名称凭据，盘点不从目标目录的前缀猜测它是哪一代。
    assert!(out.entries.iter().all(|entry| entry.path != unrelated && entry.path != fixture.staged()));
    Ok(())
}

#[test]
fn retirement_requires_a_real_task_and_generation_for_each_retry() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let next = Stage::allocate(&fixture.target)?;
    let key = fixture.database.register_stage(fixture.key, &next)?;
    let dir = cache::task_dir(&root(&fixture), key.task.0)?;
    // 将当前代复制到更大代号、前导零和旧代位置；不能仅凭文件名收录它们。
    for name in ["retry-19.json", "retry-01.json", "retry-1.json"] {
        fs::copy(dir.join("retry-2.json"), dir.join(name))?;
    }
    let mut leaves = Vec::new();
    // 夹具提供两个原始来源；退役只返回内容仍与该来源集合吻合的代号。
    let directory = File::open(dir)?;
    retry::inspected_generations(&directory, (key, 2), |leaf, _| {
        leaves.push(leaf.to_owned());
        Ok(())
    })?;
    leaves.sort();
    assert_eq!(leaves, ["retry-2.json", "retry.json"]);
    Ok(())
}
