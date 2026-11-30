//! 未知总长的顺序流可观察已收字节，速度计算无需虚构百分比。

use super::{http_fixture::Fixture, *};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn snapshot_reports_unknown_length_and_sequential_bytes_at_a_barrier() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/slow":[{"framing":"chunked","range":false,"size":262144,"gate_body":[131072,"bytes"]}]}"#)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let mut spec = DownloadSpec::new(fx.url(0, "/slow"), fx.path("file"));
    // 单连接且使用分块编码，服务端不会报告最终长度。
    spec.connections = Some(1);
    let id = manager.submit(spec)?;
    fx.read_when_available("bytes.reached")?;
    // 服务端屏障只代表已发出，另等本地写入已可观察。
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let snap = manager.snapshot(id)?;
        if snap.staged_bytes >= 65536 {
            assert_eq!(snap.total, None);
            assert_eq!(snap.eta, None);
            assert!(snap.received_bytes >= snap.staged_bytes);
            // 顺序正文尚无可用于重启的整块证据。
            assert_eq!(snap.confirmed_bytes, 0);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    fs::File::create_new(fx.path("bytes.release"))?;
    // 收到 EOF 后公开的确认量应等于文件本身。
    let end = manager.wait(id)?;
    assert_eq!(end.phase, Phase::Completed);
    assert_eq!((end.received_bytes, end.confirmed_bytes, end.in_flight_bytes), (262144, 262144, 0));
    assert_eq!(end.eta, None);
    Ok(())
}

#[test]
fn failed_ranges_count_actual_traffic_once_and_keep_confirmed_bytes_bounded() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(
        r#"{"/count":[
        {"match":{"Range":"bytes=0-1048575"},"size":1048577,"short":9001},
        {"match":{"Range":"bytes=1048576-1048576"},"size":1048577,"gate_headers":"last"},
        {"size":1048577,"repeat":true}]}"#,
    )?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let id = manager.submit(DownloadSpec::new(fx.url(0, "/count"), fx.path("bytes")))?;
    fx.read_when_available("last.reached")?;
    // 尾块被挡住时，第一块的失败和重传可以独立结算。
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let state = manager.snapshot(id)?;
        assert!(state.confirmed_bytes <= 1048577);
        if state.confirmed_bytes == 1048576 {
            assert!(state.received_bytes >= 1048576 + 9001);
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    manager.pause(id)?;
    let settled = manager.wait(id)?;
    // 暂停等待网络缓冲完成释放，长时间停留不能保留旧速度或 ETA。
    assert_eq!(settled.phase, Phase::Paused);
    assert_eq!((settled.in_flight_bytes, settled.bytes_per_second, settled.eta), (0, 0, None));
    fs::File::create_new(fx.path("last.release"))?;
    manager.resume(id)?;
    // 继续后首块不会作为新进展重复相加。
    let done = manager.wait(id)?;
    assert_eq!(done.confirmed_bytes, 1048577);
    assert!(done.received_bytes > done.confirmed_bytes);
    Ok(())
}
