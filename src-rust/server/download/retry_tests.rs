//! 以服务端日志判断是否真正重发请求。退避中的文件须让出唯一的活动槽。

use super::{http_fixture::Fixture, *};
use std::fs;
use std::time::{Duration, Instant};

#[test]
fn backoff_yields_the_only_slot_and_cancel_interrupts_retry_after() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/cool":[{"status":429,"headers":[["Retry-After","20"]],"repeat":true}]}"#)?;
    let limits = Limits { active_tasks: 1, connections: 1, per_file: 1, ..Limits::default() };
    let service = DownloadManager::for_test(limits)?;
    let id = service.submit(DownloadSpec::new(fx.url(0, "/cool"), fx.path("cool")))?;
    let deadline = Instant::now() + Duration::from_secs(3);
    // 等到明确进入无在途连接的退避阶段，独占槽才能派给下一个文件。
    while service.snapshot(id)?.phase != Phase::Backoff {
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(5));
    }
    // 较长 Retry-After 不占文件槽。其他文件须在冷却到期前完成。
    let next = service.submit(DownloadSpec::new(fx.url(0, "/file"), fx.path("next")))?;
    assert_eq!(service.wait(next)?.phase, Phase::Completed);
    let paused = service.pause(id)?;
    assert_eq!((paused.phase, paused.retries_used), (Phase::Paused, 1));
    // 暂停发生在有效预约期间，并非网络耗尽；
    // 确认和普通继续都不得重置预算或截止。
    service.ack_network_pause(id)?;
    assert_eq!(service.resume(id)?.retries_used, 1);
    service.cancel(id)?;
    assert_eq!(service.wait(id)?.phase, Phase::Cancelled);
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert_eq!(log.matches("/cool").count(), 1);
    assert!(!fx.path("cool").exists());
    Ok(())
}

#[test]
fn transient_mirror_yields_to_permanent_mirror_and_is_revisited_on_resume() -> Result<(), Box<dyn std::error::Error>> {
    // 无法表示的 Retry-After 使该源本轮失去资格，不能写坏截止或压过镜像的 404。
    let fx = Fixture::new(
        r#"{"/busy":[{"status":429,"headers":[["Retry-After","100000000000000000"]]},{"range":false}],
        "/missing":[{"status":404,"repeat":true}]}"#,
    )?;
    let manager = DownloadManager::for_test(Limits::default())?;
    let mut spec = DownloadSpec::new(fx.url(0, "/busy"), fx.path("out"));
    spec.sources.push(fx.url(0, "/missing"));
    spec.connections = Some(1);
    let id = manager.submit(spec)?;
    let paused = manager.wait(id)?;
    assert_eq!(paused.phase, Phase::Paused);
    let Some(DownloadError::NetworkPaused(reason)) = paused.error.as_deref() else { panic!("镜像限流应可恢复") };
    for detail in ["429", "重试 0 次", "404"] {
        assert!(reason.contains(detail), "暂停诊断缺少 {detail}：{reason}");
    }
    // 即使这一轮的最后一个来源是永久错误，前面被限流的可恢复源仍可在手动继续后使用。
    manager.resume(id)?;
    assert_eq!(manager.wait(id)?.phase, Phase::Completed);
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert_eq!((log.matches("/busy").count(), log.matches("/missing").count()), (2, 2));
    Ok(())
}

#[test]
fn recovers_from_one_503_but_a_403_is_never_retried() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/busy":[{"status":503},{"range":false}],"/denied":[{"status":403,"repeat":true}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    // 同一个来源单元一次繁忙后恢复，拒绝访问则立即终止该来源。
    for (route, outcome) in [("busy", Phase::Completed), ("denied", Phase::Failed)] {
        let mut spec = DownloadSpec::new(fx.url(0, &format!("/{route}")), fx.path(route));
        spec.connections = Some(1);
        let id = service.submit(spec)?;
        assert_eq!(service.wait(id)?.phase, outcome);
    }
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    // 实际请求次数同时覆盖一次可恢复失败及不可重试的错误。
    assert_eq!(log.matches("/busy").count(), 2);
    assert_eq!(log.matches("/denied").count(), 1);
    Ok(())
}
