//! 在真实 HTTP 分块传输期间杀死下载进程；迁移缓存后仅重取坏块和未提交的尾块。

use super::super::tests::{assert_file_bytes, move_fixture, new_cache, write_fixture};
use super::{crash, park_at_window};
use crate::server::download::{
    ChunkManifest, DownloadError, DownloadManager, DownloadSpec, Integrity, Limits, Phase, http_fixture::Fixture, integrity::hash_bytes,
    persistence::Store, recovery::check_moving_targets, service_lock::ServiceLock, transport::Client,
};
use std::{
    fs, io,
    path::Path,
    thread,
    time::{Duration, Instant},
};

// 与回环服务按偏移生成的九个字节独立对照，可信布局固定为 4+4+1。
const BODY: [u8; 9] = [7, 38, 69, 100, 131, 162, 193, 224, 4];

// 子进程和恢复进程各自获取真实的服务锁，不共享内存中的任务或重试计数。
fn open_manager(root: &Path, cache: &Path) -> Result<DownloadManager, DownloadError> {
    let lock = ServiceLock::acquire(&fs::File::open(root)?)?;
    let store = Store::durable(cache, lock, None)?;
    DownloadManager::with_store(Client::new()?, (Limits::default(), store))
}

pub(super) fn download_until_checkpoint(root: &Path) -> io::Result<()> {
    let url = fs::read_to_string(root.join("source"))?;
    let mut spec = DownloadSpec::new(url, root.join("payload"));
    spec.chunks = Some(ChunkManifest { length: BODY.len() as u64, chunk_size: 4, hashes: BODY.chunks(4).map(hash_bytes).collect() });
    let manager = open_manager(root, &root.join("cache")).map_err(io::Error::other)?;
    let id = manager.submit(spec).map_err(io::Error::other)?;
    // 尾块请求已到达服务器且两个完整回执已落盘，才通知父进程发送 SIGKILL。
    let deadline = Instant::now() + Duration::from_secs(5);
    let tail = root.join("tail.reached");
    // 仅看到尾请求不足以证明前两块可复用；必须同时观察到持久确认量。
    while manager.snapshot(id).map_err(io::Error::other)?.confirmed_bytes != 8 || !tail.exists() {
        if Instant::now() >= deadline {
            return Err(io::Error::new(io::ErrorKind::TimedOut, "下载工人未到达持久回执屏障"));
        }
        thread::sleep(Duration::from_millis(5));
    }
    park_at_window(root, "network")
}

#[test]
fn relocated_cache_replays_only_missing_or_corrupted_blocks_after_sigkill() -> Result<(), Box<dyn std::error::Error>> {
    let http = Fixture::new(
        r#"{"/file":[
        {"match":{"Range":"bytes=8-8"},"size":9,"gate_headers":"tail"},
        {"size":9,"repeat":true}]}"#,
    )?;
    let root = http.path("");
    let store = new_cache(&root)?;
    write_fixture(root.join("source"), http.url(0, "/file"))?;
    crash(&root, "network")?;
    let [task] = store.recover()?.try_into().ok().expect("仅一个网络下载任务");
    drop(store);
    assert_eq!(task.ranges.unwrap().confirmed, [0..4, 4..8]);
    let stage = task.stage.unwrap();
    // 同长度原位篡改中间块。首块有效，尾块从未提交。
    stage.write_at(5, b"x")?;
    stage.file().sync_data()?;
    drop(stage);

    // 目标仍在原卷，缓存本身可迁移；迁移目标父目录却会使活动暂存的身份失效。
    let old = root.join("cache");
    check_moving_targets(&old, None, |p| p.starts_with(&old))?;
    assert!(check_moving_targets(&old, None, |p| p.starts_with(&root)).is_err());
    let new = root.join("new-cache");
    move_fixture(&old, &new)?;
    // 释放回环服务器上的尾块屏障，重启的客户端才能完成之前没收到的响应。
    fs::File::create_new(root.join("tail.release"))?;
    let manager = open_manager(&root, &new)?;
    let done = manager.wait(task.key.task)?;
    assert_eq!((done.phase, done.integrity), (Phase::Completed, Some(Integrity::Verified)));
    // SIGKILL 时尾块已派出但未回执，再发不能绕过持久重试预算。
    assert!(done.retries_used > 0);
    assert_file_bytes(task.path, &BODY)?;
    let log = fs::read_to_string(root.join("requests.jsonl"))?;
    // 分别数每个范围而不是总请求数，以免好块重传与坏块漏传相抵。
    for (span, count) in [("bytes=0-3", 1), ("bytes=4-7", 2), ("bytes=8-8", 2)] {
        assert_eq!(log.matches(span).count(), count, "{log}");
    }
    manager.shutdown()?;
    check_moving_targets(&new, None, |_| true)?;
    Ok(())
}
