//! 通过实际写者和输出屏障检验拥塞隔离与实时游标。

use super::{
    NORMAL,
    test_support::{Blocked, WAIT},
};
use crate::logging::{Event, Level, Logger, Policy, sinks::Location};
use serde_json::{Value, json};
use std::{
    io::{self, Write},
    time::Duration,
};
use uuid::Uuid;

fn logger(output: impl Write + Send + 'static) -> Logger {
    Logger::with_output((Uuid::new_v4().to_string(), Policy::default()), (Location::None, output))
}

fn event(level: Level, message: &str) -> Event {
    Event::unlocated(level, ("download", "pipeline_test"), message)
}

#[test]
fn reopening_excludes_events_received_before_viewer_opened() -> io::Result<()> {
    let logger = logger(io::sink());
    // 在同一个环锁下分隔入队时刻，旧记录与新记录的可见正文完全相同。
    let mut ring = logger.pipeline.ingress.state.ring.write().unwrap();
    logger.rust(event(Level::Error, "相同记录"))?;
    let after = ring.start();
    logger.rust(event(Level::Error, "相同记录"))?;
    drop(ring);
    logger.flush(WAIT)?;
    assert_only_line(&logger.live_page(after)?, "相同记录");

    // 关闭只清内存窗口，闭窗期间不分配新的实时游标。
    logger.live_stop();
    logger.rust(event(Level::Error, "闭窗期间的记录"))?;
    logger.flush(WAIT)?;
    assert_eq!(logger.live_page(after)?["events"], json!([]));
    // 关闭时不保留旧内容，但游标仍能区分上一轮与下一轮窗口。
    let cursor = logger.live_start();
    assert_eq!(cursor, after + 1);
    logger.rust(event(Level::Error, "再打开后的记录"))?;
    logger.flush(WAIT)?;
    assert_only_line(&logger.live_page(cursor)?, "再打开后的记录");
    Ok(())
}

fn assert_only_line(page: &Value, message: &str) {
    // 发布的是最终文本，不允许从 JSON 字段重组。
    let lines = page["events"].as_array().unwrap();
    assert_eq!(lines.len(), 1, "{page}");
    assert!(lines[0].as_str().unwrap().ends_with(message));
}

#[test]
fn full_ordinary_queue_preserves_error_admission() -> io::Result<()> {
    let logger = logger(io::sink());
    let after = logger.live_start();
    // 分发器最多取走待发首条和一次匹配项，随后被实时环锁拦住。
    let lock = logger.pipeline.ingress.state.ring.write().unwrap();
    for _ in 0..NORMAL + 6 {
        if let Err(error) = logger.rust(event(Level::Info, "积压记录")) {
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
        }
    }
    logger.rust(event(Level::Critical, "必须保留的错误"))?;
    drop(lock);
    logger.flush(WAIT)?;
    // 用高优先级记录验证保留席位实际到达了实时环。
    assert!(logger.stats()["dropped"].as_u64().unwrap() >= 4);
    assert_eq!(logger.stats()["highDropped"], 0);
    assert!(
        logger.live_page(after)?["events"]
            .as_array()
            .unwrap()
            .iter()
            .any(|line| line.as_str().unwrap().ends_with("ERROR [core.download] 必须保留的错误"))
    );
    Ok(())
}

#[test]
fn stalled_console_cannot_hold_live_view_or_flush_forever() -> io::Result<()> {
    let (blocked, entered, release) = Blocked::new();
    let logger = logger(blocked);
    let after = logger.live_start();
    logger.rust(event(Level::Error, "写入已停滞终端"))?;
    // 没有后续记录或屏障，也要及时把窗口内唯一的记录交给设备。
    entered.recv_timeout(Duration::from_millis(500)).map_err(io::Error::other)?;
    // 使用控制通道刷新超时，证明慢设备不会堵住实时游标。
    logger.rust(event(Level::Critical, "实时视图仍可读取"))?;
    assert_eq!(logger.flush(Duration::from_millis(80)).unwrap_err().kind(), io::ErrorKind::TimedOut);
    assert!(logger.live_page(after)?["events"].as_array().unwrap().iter().any(|line| line.as_str().unwrap().ends_with("实时视图仍可读取")));
    drop(release);
    logger.flush(WAIT)
}

#[test]
fn ring_cursor_reports_eviction_without_unbounded_replay() -> io::Result<()> {
    let logger = logger(io::sink());
    let after = logger.live_start();
    for page in 0..17 {
        // 交替写入唯一正文让断言可以核对起点，不依赖 JSON 序列号。
        for index in 0..64 {
            logger.rust(event(Level::Error, &format!("记录 {}", page * 64 + index)))?;
        }
        logger.flush(WAIT)?;
    }
    let page = logger.live_page(after)?;
    assert_eq!(page["skipped"], 64);
    assert_eq!(page["next"], 164);
    assert_eq!(page["events"].as_array().unwrap().len(), 100);
    // 第二页用上一次的边界继续，不能把本次读取误认为又一次淘汰。
    assert!(page["events"][0].as_str().unwrap().ends_with("记录 64"));
    let next = logger.live_page(164)?;
    assert_eq!(next["skipped"], 0);
    assert!(next["events"][0].as_str().unwrap().ends_with("记录 164"));
    Ok(())
}
