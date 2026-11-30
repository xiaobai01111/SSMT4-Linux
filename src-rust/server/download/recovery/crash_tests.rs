//! 父进程在明确的持久化屏障杀死测试子进程，再从真实缓存独立恢复两次。

use super::super::{ChunkManifest, Integrity, integrity::hash_bytes};
use super::tests::{reopen_store, write_fixture};
use super::*;
use std::fs;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

// 只向被当前测试启动的子进程传递故障窗口及临时路径。
const ROOT: &str = "SSMT4_DOWNLOAD_CRASH_ROOT";
const POINT: &str = "SSMT4_DOWNLOAD_CRASH_POINT";
const CONTENT: &[u8; 4] = b"data";

// 只有进入真正的故障窗口才写标志；
// 虚假唤醒也不能使子进程正常退出。
fn park_at_window(directory: &Path, point: &str) -> io::Result<()> {
    write_fixture(directory.join("reached"), point)?;
    loop {
        std::thread::park();
    }
}

// 使用真实的目标占用、目录和文件登记，不模拟日志提交。
fn setup(store: &TransferJournal, root: &Path) -> io::Result<(Target, Stage, Generation)> {
    // 输出与缓存同属此测试，但使用不同的路径和固定句柄。
    let target = Target::anchor(&root.join("payload"))?;
    let spec = DownloadSpec::new("https://example.test/archive?q=temporary", target.path());
    let task = store.reserve(&target, &spec, None)?;
    let stage = Stage::allocate(&target)?;
    let key = store.register_stage(Generation::initial(task), &stage)?;
    stage.write_at(0, CONTENT)?;
    Ok((target, stage, key))
}

// 第一个确认块不覆盖整个表示，重启仍需排队获取第二块。
fn range_window(store: &TransferJournal, stage: &Stage, args: (Generation, &str)) -> io::Result<()> {
    let (key, point) = args;
    let proof = RangeLayout {
        source_index: 0,
        final_url: "https://example.test/archive?q=temporary".into(),
        strong_etag: Some("\"a\"".into()),
        length: 8,
        chunk_size: 4,
    };
    store.begin_ranges(key, (&proof, None))?;
    // 同步与提交的子进程退出点对应两个独立操作。
    match point {
        "synced" => stage.file().sync_data()?,
        "checkpoint" | "before_commit" => {
            let inserted = store.checkpoint(key, stage.file(), Block { offset: 0, bytes: CONTENT })?;
            assert!(inserted);
        }
        _ => (),
    }
    Ok(())
}

// SHA-256 来自当前测试字节，但没有外部摘要声明，恢复后仍保留未校验状态。
fn prepare_publication_window(store: &TransferJournal, stage: &Stage, key: Generation) -> io::Result<()> {
    store.record_eof(key, stage.file(), CONTENT.len() as u64)?;
    store.set_phase(key, Change { phase: Phase::Verifying, intent: None, error: None })?;
    store.prepare_publication(
        key,
        stage,
        Publication { length: CONTENT.len() as u64, digest: hash_bytes(CONTENT), integrity: Integrity::Unverified },
    )
}

fn publish_window(store: &TransferJournal, files: (&Target, &Stage), args: (Generation, &str)) -> io::Result<()> {
    let (target, stage) = files;
    let (key, point) = args;
    prepare_publication_window(store, stage, key)?;
    // 仅改名的窗口必须留下暂存目录。正式发布路径随后还要同步两个目录。
    match point {
        "renamed" => stage.rename_data(target)?,
        "directories" => stage.publish(target)?,
        "completed" => {
            stage.publish(target)?;
            store.complete_publication(key)?;
        }
        _ => (),
    }
    Ok(())
}

#[path = "retransmit_tests.rs"]
mod retransmit_tests;

/// 独立子进程入口。普通测试遍历不会执行任何杀进程用的准备。
#[test]
fn crash_worker() -> io::Result<()> {
    let Some(path) = std::env::var_os(ROOT) else {
        return Ok(());
    };
    let dir = PathBuf::from(path);
    let point = std::env::var(POINT).map_err(io::Error::other)?;
    if point == "network" {
        return retransmit_tests::download_until_checkpoint(&dir);
    }
    let store = super::tests::new_cache(&dir)?;
    let (target, stage, generation) = setup(&store, &dir)?;
    if matches!(point.as_str(), "written" | "synced" | "before_commit" | "checkpoint") {
        range_window(&store, &stage, (generation, &point))?;
    } else {
        publish_window(&store, (&target, &stage), (generation, &point))?;
    }
    // 父进程观察到此文件后即发 SIGKILL，子进程不会正常析构暂存句柄。
    park_at_window(&dir, &point)
}

// 正文已同步，回执尚未提交；保留固定文件句柄，等待父进程强制终止。
pub(super) fn halt_before_checkpoint_commit() {
    let point = std::env::var(POINT);
    if point.as_deref() != Ok("before_commit") {
        return;
    }
    let root = PathBuf::from(std::env::var_os(ROOT).expect("测试回执需要临时根"));
    park_at_window(&root, "before_commit").expect("测试子进程未能发出回执屏障");
}

// 既观察磁盘屏障也检查子进程退出，避免将启动失败误认为预期的强制终止。
fn reached(worker: &mut Child, directory: &Path) -> io::Result<()> {
    let timeout = Instant::now() + Duration::from_secs(5);
    let marker = directory.join("reached");
    while !marker.exists() {
        if worker.try_wait()?.is_some() || Instant::now() >= timeout {
            return Err(io::Error::other("崩溃工人未抵达检查点"));
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(())
}

fn crash(directory: &Path, point: &str) -> io::Result<()> {
    let mut worker = Command::new(std::env::current_exe()?)
        .args(["--exact", "server::download::recovery::crash_tests::crash_worker"])
        .env(ROOT, directory)
        .env(POINT, point)
        .spawn()?;
    // 等到子进程完成当前生产路径中的最后一项操作，才发送信号。
    let waited = reached(&mut worker, directory);
    // 即使等待超时也回收工人，测试失败不会留下挂起进程。
    let killed = worker.kill();
    let status = worker.wait()?;
    waited?;
    killed?;
    assert_eq!(status.signal(), Some(9));
    Ok(())
}

// 每次查询通过公开的恢复入口；处理结果保持一个稳定任务 ID。
fn only_task(directory: &Path) -> io::Result<Recovered> {
    let tasks = reopen_store(directory).recover()?;
    let [task] = tasks.try_into().ok().expect("崩溃夹具仅提交一个任务");
    Ok(task)
}

fn inspect_ranges(directory: &Path, point: &str) -> io::Result<()> {
    let task = only_task(directory)?;
    assert_eq!(task.phase, Phase::Queued);
    assert!(task.stage.is_some());
    let ranges = task.ranges.as_ref().unwrap();
    let count = usize::from(point == "checkpoint");
    assert_eq!(ranges.confirmed.len(), count);
    // 不仅检查数量，还校对确认的范围和短正文的最终文件不可见。
    if count != 0 {
        assert_eq!(ranges.confirmed[0], 0..4);
    }
    assert!(!task.path.exists());
    Ok(())
}

// 已完成状态只有和目标字节匹配才算这个用例的成功条件。
fn inspect_published(directory: &Path) -> io::Result<()> {
    let task = only_task(directory)?;
    assert_eq!(task.phase, Phase::Completed);
    assert_eq!(task.publication.unwrap().integrity, Integrity::Unverified);
    let actual = fs::read(&task.path)?;
    assert_eq!(actual, CONTENT);
    Ok(())
}

/// 写后、同步后以及事务提交后的区间状态不同，重复恢复不增加任何确认量。
#[test]
fn recovers_exact_committed_ranges_after_forced_exit() -> io::Result<()> {
    for point in ["written", "synced", "before_commit", "checkpoint"] {
        let dir = tempfile::tempdir()?;
        crash(dir.path(), point)?;
        inspect_ranges(dir.path(), point)?;
        inspect_ranges(dir.path(), point)?;
    }
    Ok(())
}

/// 发布前和改名后都可离线对账。重复恢复不会创建另一个 inode。
#[test]
fn replays_publishing_windows_idempotently_after_forced_exit() -> io::Result<()> {
    // 目标已存在时额外核对 inode 保持稳定。
    for point in ["prepared", "renamed", "directories", "completed"] {
        let dir = tempfile::tempdir()?;
        crash(dir.path(), point)?;
        inspect_published(dir.path())?;
        let original = pinned_identity(&dir.path().join("payload"))?;
        inspect_published(dir.path())?;
        assert_eq!(pinned_identity(&dir.path().join("payload"))?, original);
    }
    Ok(())
}

// 发布前后分别重新开 fd 读取身份，内容相同并不能排除二次发布。
fn pinned_identity(path: &Path) -> io::Result<Identity> {
    let pinned = fs::File::open(path)?;
    identity(&pinned)
}

/// 正常退出后，速率、查询部分和可信摘要保持原始调用意图。
#[test]
fn retains_pause_cancel_and_original_request_after_reopen() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let store = super::tests::new_cache(dir.path())?;
    let mut ids = Vec::new();
    for (name, phase, intent) in
        [("run", Phase::Downloading, Intent::Run), ("pause", Phase::Pausing, Intent::Pause), ("cancel", Phase::Cancelling, Intent::Cancel)]
    {
        let target = Target::anchor(&dir.path().join(name))?;
        let mut spec = DownloadSpec::new("https://example.test/a?token=fixture", target.path());
        spec.bytes_per_second = Some(u64::MAX);
        spec.chunks = Some(ChunkManifest { length: 4, chunk_size: 4, hashes: vec![hash_bytes(CONTENT)] });
        let key = Generation::initial(store.reserve(&target, &spec, None)?);
        store.set_phase(key, Change { phase, intent: Some(intent), error: None })?;
        ids.push(key);
    }
    // 退出没有改变 Run 意图，新服务重新排队；暂停和取消不会启动请求。
    drop(store);
    let result = reopen_store(dir.path()).recover()?;
    let phases: Vec<_> = result.iter().map(|job| job.phase).collect();
    assert_eq!(phases, [Phase::Queued, Phase::Paused, Phase::Cancelled]);
    assert_eq!(result.iter().map(|job| job.key).collect::<Vec<_>>(), ids);
    // 持久化的是原始参数，而非调度器的瞬时统计或推断出的弱摘要。
    let spec = result[1].spec.as_ref().unwrap();
    assert_eq!(spec.bytes_per_second, Some(u64::MAX));
    assert_eq!(spec.chunks.as_ref().unwrap().hashes, [hash_bytes(CONTENT)]);
    assert_eq!(spec.sources, ["https://example.test/a?token=fixture"]);
    assert!(result.iter().all(|job| job.error.is_none()));
    Ok(())
}
