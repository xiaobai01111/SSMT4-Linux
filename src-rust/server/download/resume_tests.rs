//! 暂停期间即使 dev/ino 未变，也只有经过读回验证的已提交区间能跳过网络。

use super::{http_fixture::Fixture, *};
use std::fs::{self, File};
use std::os::unix::fs::FileExt;
use std::time::{Duration, Instant};

#[test]
fn recovered_paused_sequential_eof_publishes_without_an_http_request() -> Result<(), Box<dyn std::error::Error>> {
    use super::recovery::{Change, Generation, Intent};
    let root = tempfile::tempdir()?;
    let store = persistence::Store::temporary()?;
    let bytes = b"complete sequential body";
    // 来源没有运行服务。只有经过身份和长度对账的完整 EOF 可以离线发布。
    let mut spec = DownloadSpec::new("http://127.0.0.1:9/file", root.path().join("result"));
    spec.sha256 = Some(integrity::hash_bytes(bytes));
    let target = storage::Target::anchor(&spec.target)?;
    let db = store.share()?;
    // 按生产顺序登记目标和固定暂存，先同步完整正文再提交用户意图。
    let id = db.reserve(&target, &spec, None)?;
    let stage = storage::Stage::allocate(&target)?;
    let key = db.register_stage(Generation::initial(id), &stage)?;
    stage.write_at(0, bytes)?;
    db.record_eof(key, stage.file(), bytes.len() as u64)?;
    db.set_phase(key, Change { phase: Phase::Paused, intent: Some(Intent::Pause), error: None })?;
    drop((db, stage));
    // 新调度器从缓存日志和磁盘重建，旧活动句柄均已释放。
    let manager = DownloadManager::with_store(transport::Client::new()?, (Limits::default(), store))?;
    let paused = manager.snapshot(id)?;
    assert_eq!((paused.phase, paused.staged_bytes, paused.confirmed_bytes), (Phase::Paused, bytes.len() as u64, 0));
    manager.resume(id)?;
    let done = manager.wait(id)?;
    // 没有可用服务，传输量与预算可分别检出错误探测和重传。
    assert_eq!((done.phase, done.integrity), (Phase::Completed, Some(Integrity::Verified)));
    assert_eq!((done.received_bytes, done.retries_used), (0, 0));
    let published = fs::read(spec.target)?;
    assert_eq!(published, bytes);
    Ok(())
}

#[test]
fn stale_worker_cannot_free_the_new_generation_after_a_terminal_write_fails() -> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let store = persistence::Store::temporary()?;
    let db = store.share()?;
    let spec = DownloadSpec::new("http://127.0.0.1:9/file", root.path().join("out"));
    let target = storage::Target::anchor(&spec.target)?;
    let id = db.reserve(&target, &spec, None)?;
    let limiter = transport::rate_limit::GlobalLimiter::new(0).task(0);
    let stale = task::Task::queued(id, spec.clone(), (target.location()?, limiter, false));
    // 下一代已经登记。旧工人到达时，它手里的 generation 不再有权释放目标。
    let stage = storage::Stage::allocate(&target)?;
    let key = db.register_stage(stale.key(), &stage)?;
    assert!(key.number > stale.key().number);
    stale.finish(Err(DownloadError::Transport("网络中断".into())), Some(&db));
    let blocked = stale.snapshot();
    assert_eq!(blocked.phase, Phase::RecoveryConflict);
    assert!(blocked.error.is_some());
    // 新任务的入库仍被拒绝，证明失败回执没有让另一个任务取得同名文件。
    assert_eq!(db.reserve(&target, &spec, None).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    Ok(())
}

#[test]
fn corrupted_synced_range_is_retracted_and_transferred_again() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(
        r#"{"/ledger":[
        {"match":{"Range":"bytes=1048576-1048576"},"size":1048577,"gate_headers":"tail"},
        {"size":1048577,"repeat":true}]}"#,
    )?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let id = manager.submit(DownloadSpec::new(fx.url(0, "/ledger"), fx.path("result")))?;
    fx.read_when_available("tail.reached")?;
    // 只有第一块完成持久提交后，才允许模拟本地损坏。
    let deadline = Instant::now() + Duration::from_secs(6);
    while manager.snapshot(id)?.confirmed_bytes != 1048576 {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    manager.pause(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Paused);
    // 复用同一普通 inode 改写字节，长度和强 ETag 仍与原检查点一致。
    let stage = fs::read_dir(fx.path(""))?
        .filter_map(Result::ok)
        .find(|e| e.file_name().as_encoded_bytes().starts_with(b".ssmt4-download-"))
        .unwrap();
    let mut options = File::options();
    let access = options.write(true);
    let file = access.open(stage.path().join("data"))?;
    file.write_all_at(b"corrupted", 319)?;
    file.sync_data()?;
    File::create_new(fx.path("tail.release"))?;
    // 不改服务器 ETag，只修改磁盘字节。
    // 排除因远端换代而触发重新下载。
    manager.resume(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    // 同一区间第二次请求表明恢复时撤销了损坏的确认行。
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert_eq!(log.matches("bytes=0-1048575").count(), 2);
    // 以原始偏移公式独立核验被修复的结果。
    let data = fs::read(fx.path("result"))?;
    assert!(data.iter().enumerate().all(|(i, b)| *b == ((i * 31 + 7) % 251) as u8));
    Ok(())
}

// 缓存租约与目标分开。每次打开都创建独立队列，从持久日志还原状态。
fn reopen_cache(root: &std::path::Path) -> Result<DownloadManager, DownloadError> {
    let lock = service_lock::ServiceLock::acquire(&File::open(root)?)?;
    let store = persistence::Store::durable(root, lock, None)?;
    let limits = Limits { active_tasks: 1, per_file: 1, connections: 1, ..Limits::default() };
    DownloadManager::with_store(transport::Client::new()?, (limits, store))
}

fn assert_network_pause(snapshot: TaskSnapshot) {
    assert_eq!((snapshot.phase, snapshot.confirmed_bytes), (Phase::Paused, 8));
    let Some(DownloadError::NetworkPaused(reason)) = snapshot.error.as_deref() else { panic!("短读应可恢复") };
    assert!(reason.contains("正文") && reason.contains("重试 3 次"));
    assert_eq!(reason.matches("已暂停").count(), 1);
}

#[test]
fn exhausted_range_survives_restart_and_ack_without_touching_the_network() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(
        r#"{"/gone":[{"status":410,"repeat":true}],
        "/blocks":[{"match":{"Range":"bytes=8-8"},"size":9,"short":0,"repeat":true},
        {"size":9,"repeat":true}]}"#,
    )?;
    let cache = tempfile::tempdir()?;
    let manager = reopen_cache(cache.path())?;
    let bytes = [7, 38, 69, 100, 131, 162, 193, 224, 4];
    // 唯一工作槽只能顺序交付完整块；
    // 尾块重复断流并耗尽三次自动重试。
    let mut spec = DownloadSpec::new(fx.url(0, "/gone"), fx.path("payload"));
    spec.sources.push(fx.url(0, "/blocks"));
    spec.chunks = Some(ChunkManifest { length: 9, chunk_size: 4, hashes: bytes.chunks(4).map(integrity::hash_bytes).collect() });
    let id = manager.submit(spec)?;
    assert_network_pause(manager.wait(id)?);
    assert!(!fx.path("payload").exists());
    manager.shutdown()?;

    let reopened = reopen_cache(cache.path())?;
    assert_network_pause(reopened.snapshot(id)?);
    // 用真正的下一项下载作为调度屏障，证明暂停项既不占工作槽，也不会被自动派发。
    fs::create_dir(fx.path("other"))?;
    reopened.download(DownloadSpec::new(fx.url(0, "/file"), fx.path("other/file")))?;
    reopened.ack_network_pause(id)?;
    reopened.ack_network_pause(id)?;
    reopened.shutdown()?;

    let ready = reopen_cache(cache.path())?;
    let acknowledged = ready.snapshot(id)?;
    assert_eq!((acknowledged.phase, acknowledged.retries_used), (Phase::Paused, 0));
    assert!(acknowledged.error.is_none());
    // 确认与实际继续是不同提交点。此刻还不应有第 5 次尾块请求。
    let requests = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert_eq!(requests.matches("bytes=8-8").count(), 4);
    let replacement = fs::write(fx.path("scenario.json"), r#"{"/blocks":[{"size":9,"repeat":true}]}"#);
    replacement.map_err(|cause| io::Error::new(cause.kind(), format!("恢复尾块响应失败：{cause}")))?;
    ready.resume(id)?;
    assert_eq!(ready.wait(id)?.phase, Phase::Completed);
    // EOF 和完整性结论之外，再核对目标字节确实包含恢复后的尾块。
    let published = fs::read(fx.path("payload"))?;
    assert_eq!(published, bytes);
    let requests = fs::read_to_string(fx.path("requests.jsonl"))?;
    // 仅尾块再发；保留活动镜像，不能因用户继续而重新访问已下架的主来源。
    assert_eq!(requests.matches("/gone").count(), 1);
    assert_eq!(requests.matches("bytes=0-3").count(), 1);
    assert_eq!(requests.matches("bytes=4-7").count(), 1);
    assert_eq!(requests.matches("bytes=8-8").count(), 5);
    Ok(())
}
