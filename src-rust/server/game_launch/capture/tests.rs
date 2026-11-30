//! 用真实的 Relay 与协议帧验证警告，不把正常退出状态替换成采集失败。

use super::*;
use crate::logging::business::relay::Relay;
use std::{io::Write, os::unix::net::UnixStream, sync::mpsc};

fn completed(capture: &mut Capture<'_>, counts: [u64; 2]) -> io::Result<()> {
    let [records, discarded] = counts;
    let frames = [
        json!({"kind":"start","pid":42,"fields":{}}),
        json!({"kind":"exit","code":0,"signal":null}),
        json!({"kind":"counts","records":records,"discarded":discarded,"pipeEof":{"stdout":true,"stderr":true}}),
    ];
    // 走正常帧解析，而不是直接设置 PID、退出状态或采集计数。
    let frames = frames.map(|frame| format!("{frame}\n")).concat();
    capture.drain(frames.as_bytes())?;
    capture.check_completion();
    assert!(capture.exited && !capture.failed);
    Ok(())
}

#[test]
fn healthy_exit_stays_clean_but_collector_discards_are_visible() -> io::Result<()> {
    for discarded in [0, 7] {
        // 固定退出码，只改变采集器弃置量，以隔离日志警告来源。
        let mut capture = Capture::with_writer("sample", Writer::Desktop(Relay::start(io::sink())?));
        completed(&mut capture, [17, discarded])?;
        let expected = if discarded == 0 { json!([]) } else { json!([{"kind":"collectorDropped","count":discarded}]) };
        assert_eq!(json!(capture.finish()), expected);
    }
    Ok(())
}

#[test]
fn broken_relay_on_success_marks_unconfirmed_without_guessing_count() -> io::Result<()> {
    let (sender, peer) = UnixStream::pair()?;
    // 记录可以先入队；直到真实写入或收尾才知道对端已经断开。
    drop(peer);
    let mut capture = Capture::with_writer("sample", Writer::Desktop(Relay::start(sender)?));
    completed(&mut capture, [17, 0])?;
    assert_eq!(json!(capture.finish()), json!([{"kind":"relayUnavailable"}]));
    Ok(())
}

struct PauseFirst(Option<(mpsc::Sender<()>, mpsc::Receiver<()>)>);

impl Write for PauseFirst {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> /* 放行后 n = bytes.len()；这里不模拟部分写入。 */ {
        let ready = self.hold_first();
        ready.map(|()| bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl PauseFirst {
    fn hold_first(&mut self) -> io::Result<()> {
        // 只阻塞一次；测试填满队列后显式释放，排空不依赖休眠或线程速度。
        if let Some((entered, resume)) = self.0.take() {
            let notified = entered.send(());
            notified.map_err(io::Error::other)?;
            resume.recv_timeout(std::time::Duration::from_secs(3)).map_err(io::Error::other)?;
        }
        Ok(())
    }
}

#[test]
fn relay_backpressure_reports_only_rejected_records() -> io::Result<()> {
    let (entered, active) = mpsc::channel();
    let (resume, blocked) = mpsc::channel();
    let mut capture = Capture::with_writer("sample", Writer::Desktop(Relay::start(PauseFirst(Some((entered, blocked))))?));
    capture.opened(None);
    // 先确认队首已被对端占住，避免生产者比转发线程提前填队导致波动。
    active.recv_timeout(std::time::Duration::from_secs(2)).map_err(io::Error::other)?;
    offer_info_records(&capture);
    let released = resume.send(());
    released.map_err(io::Error::other)?;
    completed(&mut capture, [0, 0])?;
    let warnings = json!(capture.finish());
    // 即使排空成功，已被拒收的记录也不可能在收尾重新出现。
    let dropped = warnings.as_array().into_iter().flatten().find(|row| row["kind"] == "relayDropped");
    assert!(dropped.and_then(|row| row["count"].as_u64()).is_some_and(|count| count > 0), "{warnings}");
    Ok(())
}

fn offer_info_records(capture: &Capture<'_>) {
    for _ in 0..256 {
        // 普通 INFO 不能挤占给严重事件保留的席位。
        let event = Event::unlocated(Level::Info, ("application.stdout", "output"), "record");
        capture.external(event);
    }
}

#[test]
fn malformed_stream_does_not_hide_real_exit() -> io::Result<()> {
    let mut capture = Capture::with_writer("sample", Writer::Desktop(Relay::start(io::sink())?));
    // 超过一帧上限和无换行残帧都不会被误读成合法 JSON。
    let input = format!("{}\n{{\"kind\":\"unavailable\"}}", "a".repeat(32 * 1024));
    capture.drain(input.as_bytes())?;
    completed(&mut capture, [0, 0])?;
    assert_eq!(json!(capture.finish()), json!([{"kind":"collectorIncomplete"}]));
    Ok(())
}
