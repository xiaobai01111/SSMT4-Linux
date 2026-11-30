//! 服务级测试用响应屏障固定运行顺序，验证名额释放与同一目标互斥。

use super::http_fixture::Fixture;
use super::*;
use std::{fs, io};

#[test]
fn configured_limits_keep_defaults_and_report_invalid_values() -> Result<(), DownloadError> {
    let mut fields = super::super::config::Settings::new();
    // 部分覆盖时仍使用未指定字段的工程默认值。
    fields.insert("download_max_tasks".into(), "2".into());
    // 带宽按 u64 字节解析，不受连接数整数宽度的限制。
    fields.insert("download_global_bps".into(), "1024000".into());
    let settings = Limits::from_config(&fields)?;
    assert_eq!(settings.global_bytes_per_second, 1024000);
    let defaults = Limits::default();
    assert_eq!(
        (settings.active_tasks, settings.connections, settings.per_file, settings.network_timeout_seconds,),
        (2, defaults.connections, defaults.per_file, defaults.network_timeout_seconds,)
    );
    fields.insert("download_global_connections".into(), "bad".into());
    // 诊断点名用户能在 global.conf 中更正的键。
    assert!(Limits::from_config(&fields).unwrap_err().to_string().contains("download_global_connections"));
    // 活动任务每个至少有一个可取得的连接，矛盾的上限必须拒绝。
    let limits = Limits { connections: 1, ..settings };
    assert!(DownloadManager::for_test(limits).is_err());
    Ok(())
}

#[test]
fn active_files_are_bounded_and_failures_release_the_slot() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/first":[{"gate_headers":"one","status":404}],"/second":[{"gate_headers":"two","range":false}]}"#)?;
    let manager = DownloadManager::for_test(Limits { active_tasks: 2, connections: 2, per_file: 1, ..Limits::default() })?;
    // 两个已确认抵达的网络屏障使本次采样有确定的并发峰值。
    fs::create_dir(fx.path("other"))?;
    let first = manager.submit(DownloadSpec::new(fx.url(0, "/first"), fx.path("first")))?;
    let second = manager.submit(DownloadSpec::new(fx.url(0, "/second"), fx.path("other/second")))?;
    fx.read_when_available("one.reached")?;
    fx.read_when_available("two.reached")?;
    let waiting = manager.submit(DownloadSpec::new(fx.url(0, "/file"), fx.path("third")))?;
    assert_eq!(manager.snapshot(waiting)?.phase, Phase::Queued);
    // 等待任务的结果与失败任务的结果分别保存在同一个目录里。
    assert_eq!(manager.list().len(), 3);
    // 释放一个服务端屏障。失败任务占用的名额应立即投入下一个排队任务。
    let release = fs::File::create_new(fx.path("one.release"))?;
    drop(release);
    assert_eq!(manager.wait(first)?.phase, Phase::Failed);
    assert_eq!(manager.wait(waiting)?.phase, Phase::Completed);
    assert!(!fx.path("first").exists());
    fs::File::create_new(fx.path("two.release"))?;
    assert_eq!(manager.wait(second)?.phase, Phase::Completed);
    manager.shutdown()?;
    Ok(())
}

#[test]
fn duplicate_destinations_have_exactly_one_owner() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/hold":[{"gate_headers":"hold","range":false,"repeat":true}]}"#)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    // 两个相同的请求应由同一父目录身份与叶名互斥。
    let request = DownloadSpec::new(fx.url(0, "/hold"), fx.path("exclusive"));
    let first = manager.submit(request.clone())?;
    fx.read_when_available("hold.reached")?;
    assert!(matches!(manager.submit(request), Err(DownloadError::Io(e)) if e.kind()==io::ErrorKind::AlreadyExists));
    fs::File::create_new(fx.path("hold.release"))?;
    assert_eq!(manager.wait(first)?.phase, Phase::Completed);
    manager.shutdown()?;
    // shutdown 返回后所有排队调用均应得到稳定的关闭错误。
    let next = DownloadSpec::new(fx.url(0, "/file"), fx.path("late"));
    assert!(matches!(manager.submit(next), Err(DownloadError::Closed)));
    Ok(())
}

#[test]
fn three_connection_slots_are_shared_by_two_files() -> Result<(), Box<dyn std::error::Error>> {
    let plan = r#"{
        "/a":[{"match":{"Range":"bytes=0-0"},"size":2097153},
              {"match":{"Range":"bytes=0-1048575"},"size":2097153,"gate_headers":"left"},
              {"match":{"Range":"bytes=1048576-2097151"},"size":2097153,"gate_headers":"right"},
              {"size":2097153,"repeat":true}],
        "/b":[{"range":false,"gate_headers":"whole"}]
    }"#;
    let mut fx = Fixture::new(plan)?;
    let manager = DownloadManager::for_test(Limits { active_tasks: 2, connections: 3, per_file: 3, ..Limits::default() })?;
    let a = manager.submit(DownloadSpec::new(fx.url(0, "/a"), fx.path("a")))?;
    fx.read_when_available("left.reached")?;
    fx.read_when_available("right.reached")?;
    // 即使目标卷只能按目录串行，两份文件仍能独立竞争全局连接。
    fs::create_dir(fx.path("other"))?;
    let b = manager.submit(DownloadSpec::new(fx.url(0, "/b"), fx.path("other/b")))?;
    // 第一个文件仍受阻时，第二个文件已经得到保留给它的连接。
    fx.read_when_available("whole.reached")?;
    // 三个响应都停在发头之前，额外的尾块此时还不能获得连接。
    let active = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert!(!active.contains("bytes=2097152-2097152"), "{active}");
    // 第一份文件的两个连接和第二份文件的顺序连接同时存在。
    for release in ["left.release", "right.release", "whole.release"] {
        fs::File::create_new(fx.path(release))?;
    }
    assert_eq!(manager.wait(a)?.phase, Phase::Completed);
    assert_eq!(manager.wait(b)?.phase, Phase::Completed);
    Ok(())
}
