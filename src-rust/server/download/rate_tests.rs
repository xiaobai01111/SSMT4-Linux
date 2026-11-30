//! 所有真实正文都在同一服务内争用全局配额，计时容差只放宽测试机调度的抖动。

use super::{http_fixture::Fixture, *};
use std::time::{Duration, Instant};
use std::{fs, thread};

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn several_tasks_share_one_global_burst_and_still_finish() -> TestResult {
    let fx = Fixture::new(r#"{"/limited":[{"size":32768,"repeat":true}]}"#)?;
    let limits = Limits { global_bytes_per_second: 49152, ..Limits::default() };
    let manager = DownloadManager::for_test(limits)?;
    // 三份文件共同争用在服务创建时分配的桶。
    let begin = Instant::now();
    let mut tasks = Vec::new();
    for index in 0..3 {
        // 各任务使用独立目标目录，测量的是带宽等待，不受文件名互斥影响。
        let dir = fx.path(&format!("target-{index}"));
        fs::create_dir(&dir)?;
        let spec = DownloadSpec::new(fx.url(0, "/limited"), dir.join("file"));
        tasks.push(manager.submit(spec)?);
    }
    for id in tasks {
        assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    }
    let elapsed = begin.elapsed();
    // 三文件累计 96 KiB，扣除全局初始突发仍约需 1.75 秒以上。
    assert!(elapsed >= Duration::from_millis(1550), "{elapsed:?}");
    assert!(elapsed < Duration::from_secs(15), "{elapsed:?}");
    // 真实限速必须保留每个任务完整的字节序列。
    let reference = fs::read(fx.path("target-0/file"))?;
    for index in [1, 2] {
        let bytes = fs::read(fx.path(&format!("target-{index}/file")))?;
        assert_eq!(bytes, reference);
    }
    Ok(())
}

#[test]
fn one_byte_per_second_makes_progress_and_cancel_interrupts_the_wait() -> TestResult {
    let fx = Fixture::new(r#"{"/slow":[{"size":5,"range":false,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let mut spec = DownloadSpec::new(fx.url(0, "/slow"), fx.path("absent"));
    spec.connections = Some(1);
    spec.bytes_per_second = Some(1);
    let begin = Instant::now();
    let id = manager.submit(spec)?;
    // 只给一个初始字节，第二个字节必须靠时间补给才能交付。
    while manager.snapshot(id)?.staged_bytes < 2 {
        assert!(begin.elapsed() < Duration::from_secs(6));
        thread::sleep(Duration::from_millis(10));
    }
    assert!(begin.elapsed() >= Duration::from_millis(850));
    // 等待第三个字节补给时取消，停止不应耗尽一整个补给周期。
    let interrupted = Instant::now();
    manager.cancel(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Cancelled);
    assert!(interrupted.elapsed() < Duration::from_millis(750));
    assert!(!fx.path("absent").exists());
    Ok(())
}

#[test]
fn new_small_file_can_finish_while_a_multi_connection_file_is_limited() -> TestResult {
    let fx = Fixture::new(r#"{"/many":[{"size":131072,"repeat":true}],"/small":[{"size":256,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits { global_bytes_per_second: 16384, ..Limits::default() })?;
    // 可信清单使大任务可同时发出四个 16 KiB 范围。
    use sha2::{Digest, Sha256};
    let body: Vec<u8> = (0..131072).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let hashes = body.chunks(16384).map(|b| Sha256::digest(b).into()).collect();
    let mut first = DownloadSpec::new(fx.url(0, "/many"), fx.path("first"));
    first.chunks = Some(ChunkManifest { length: 131072, chunk_size: 16384, hashes });
    let large = manager.submit(first)?;
    let deadline = Instant::now() + Duration::from_secs(6);
    while manager.snapshot(large)?.received_bytes < 256 {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(10));
    }
    // 第一项已实际收到字节后才加入新任务，覆盖动态竞争。
    let started = Instant::now();
    fs::create_dir(fx.path("other"))?;
    let small = manager.submit(DownloadSpec::new(fx.url(0, "/small"), fx.path("other/small")))?;
    assert_eq!(manager.wait(small)?.phase, Phase::Completed);
    assert!(started.elapsed() < Duration::from_secs(4));
    // 一个晚到的普通小任务不需要等待大任务释放全部带宽。
    assert_ne!(manager.snapshot(large)?.phase, Phase::Completed);
    manager.cancel(large)?;
    assert_eq!(manager.wait(large)?.phase, Phase::Cancelled);
    Ok(())
}
