//! 控制命令只有在旧工人出清后才进入稳定状态，发布与取消有确定的次序。

use super::{http_fixture::Fixture, *};
use std::fs;

#[test]
fn pause_resume_and_cancel_drain_real_network_workers() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/slow":[{"gate_body":[32,"blocked"],"range":false},{"range":false,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    // 由服务端确认已经写入一部分响应，消除与连接建立的时序竞争。
    let id = manager.submit(DownloadSpec::new(fx.url(0, "/slow"), fx.path("pause")))?;
    fx.read_when_available("blocked.reached")?;
    assert_eq!(manager.pause(id)?.phase, Phase::Pausing);
    assert!(matches!(manager.pause(id)?.phase, Phase::Pausing | Phase::Paused));
    // 以稳定状态作为读取文件及继续下载的边界。
    assert_eq!(manager.wait(id)?.phase, Phase::Paused);
    assert!(!fx.path("pause").exists());
    fs::File::create_new(fx.path("blocked.release"))?;
    manager.resume(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    assert!(manager.cancel(id).is_err());
    let content = fs::read(fx.path("pause"))?;
    assert_eq!(content.len(), 65537);
    Ok(())
}

#[test]
fn cancelled_queued_and_running_tasks_cannot_publish() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/slow":[{"gate_body":[32,"active"],"range":false,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits { active_tasks: 1, connections: 1, per_file: 1, ..Limits::default() })?;
    let active = manager.submit(DownloadSpec::new(fx.url(0, "/slow"), fx.path("first")))?;
    fx.read_when_available("active.reached")?;
    // 此时唯一的任务槽已被占用，第二个 ID 只能走排队控制分支。
    let queued = manager.submit(DownloadSpec::new(fx.url(0, "/file"), fx.path("second")))?;
    assert_eq!(manager.pause(queued)?.phase, Phase::Paused);
    assert_eq!(manager.cancel(queued)?.phase, Phase::Cancelled);
    // 在途请求也必须退出后才回报 Cancelled。
    manager.cancel(active)?;
    // 从队列取消和从网络取消最终具有相同的幂等语义。
    for (id, filename) in [(active, "first"), (queued, "second")] {
        assert_eq!(manager.wait(id)?.phase, Phase::Cancelled);
        assert_eq!(manager.cancel(id)?.phase, Phase::Cancelled);
        assert!(manager.resume(id).is_err());
        assert!(!fx.path(filename).exists());
    }
    Ok(())
}

#[test]
fn paused_file_reuses_the_synced_first_block() -> Result<(), Box<dyn std::error::Error>> {
    let plan = r#"{"/r":[
        {"match":{"Range":"bytes=1048576-2097151"},"size":2097153,"gate_headers":"middle"},
        {"match":{"Range":"bytes=2097152-2097152"},"size":2097153,"gate_headers":"tail"},
        {"size":2097153,"repeat":true}
    ]}"#;
    let mut fx = Fixture::new(plan)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let id = manager.submit(DownloadSpec::new(fx.url(0, "/r"), fx.path("result")))?;
    fx.read_when_available("middle.reached")?;
    fx.read_when_available("tail.reached")?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    // 看到本地已同步的回执，再中断仍在等待响应头的另外两条连接。
    while manager.snapshot(id)?.confirmed_bytes != 1048576 {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    manager.pause(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Paused);
    for name in ["middle.release", "tail.release"] {
        fs::File::create_new(fx.path(name))?;
    }
    manager.resume(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    // 日志记录服务端实际收到的请求，覆盖探测和重建连接。
    let requests = fs::read_to_string(fx.path("requests.jsonl"))?;
    // 第一个缺块做带条件的复核，已经确认的第一块及探测前缀都只取过一次。
    assert_eq!(requests.matches("bytes=0-1048575").count(), 1);
    assert_eq!(requests.matches("\"bytes=0-0\"").count(), 1);
    let published = fs::read(fx.path("result"))?;
    assert!(published.iter().enumerate().all(|(i, b)| *b == ((i * 31 + 7) % 251) as u8));
    Ok(())
}

#[test]
fn accepted_cancel_beats_the_last_network_failure_receipt() -> Result<(), DownloadError> {
    let root = tempfile::tempdir()?;
    let store = persistence::Store::temporary()?;
    let db = store.share()?;
    let spec = DownloadSpec::new("https://example.test/file", root.path().join("cancel"));
    let target = storage::Target::anchor(&spec.target)?;
    let id = db.reserve(&target, &spec, None)?;
    let limiter = transport::rate_limit::GlobalLimiter::new(0).task(0);
    let task = task::Task::queued(id, spec, (target.location()?, limiter, true));
    // 直接控制已经领到执行权的工人，确定性重现最后一次失败与取消结算的顺序。
    assert!(task.start());
    assert_eq!(task.control(task::Command::Cancel, &db)?.0.phase, Phase::Cancelling);
    // 稳定回执晚于发出的取消；即便在退出前已读到网络故障也不得改判为暂停。
    task.finish(Err(DownloadError::NetworkPaused("连接超时，已暂停".into())), Some(&db));
    assert_eq!(task.settled().phase, Phase::Cancelled);
    assert!(task.snapshot().error.is_none());
    // 仅检查本进程的 Condvar 回执不足以证明取消优先，磁盘意图也须一致。
    let recovered = db.recover()?;
    assert_eq!(recovered[0].phase, Phase::Cancelled);
    assert!(!recovered[0].network_paused);
    Ok(())
}
