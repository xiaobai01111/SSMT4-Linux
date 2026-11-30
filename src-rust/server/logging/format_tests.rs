//! 核对统一文本的单行边界及私有协议的错误边界。

use super::*;
use std::{io, time::Instant};
use time::OffsetDateTime;

fn normalized(source: Source, mut event: Event) -> io::Result<format::LogEvent> {
    // 模拟写者在入队前限长，再使用真正的格式化流程。
    event.bound();
    format::normalize_received(source, event, (OffsetDateTime::now_utc(), Instant::now()))
}

#[test]
fn single_line_uses_utc_and_never_includes_thread_name() -> io::Result<()> {
    let mut event = Event::unlocated(Level::Warning, ("download", "retry"), "读取失败\n准备重试");
    // 以非 UTC 时间验证时区转换，并确保一个事件不会展开成两条物理行。
    event.timestamp = Some("2026-11-26T18:30:00.123+08:00".into());
    event.thread_name = Some("worker".into());
    event.cause = Some("暂时不可用\n额外原因".into());
    event.stack = Some("frame_a\nframe_b".into());
    let line = normalized(Source::Rust, event)?.text_line(1);
    assert_eq!(line, "2026-11-26 10:30:00.123 WARNING [core.download] 读取失败\\n准备重试：暂时不可用\\n额外原因 | frame_a\\nframe_b\n");
    Ok(())
}

#[test]
fn unclassified_game_stderr_is_info_not_error() -> io::Result<()> {
    let event = Event::unlocated(Level::Unknown, ("application.stderr", "output"), "未标注等级");
    assert!(normalized(Source::External, event)?.text_line(1).ends_with("INFO [application.stderr] 未标注等级\n"));
    Ok(())
}

#[test]
fn diagnostic_text_keeps_credentials_and_paths_but_not_terminal_commands() -> io::Result<()> {
    // 仅清理控制序列；不能让正文里的凭据或本机路径吞掉故障原因。
    let mut event = Event::unlocated(Level::Warning, ("nuxt", "console_message"), "pa\u{1b}[37mssword=fixture-value");
    event.target = Some("frontend.render".into());
    event.cause = Some("请求失败\r\nAuthorization: Bearer fixture-token".into());
    event.stack = Some("at /home/fixture/private.ts\u{1b}]52;discard\u{7}".into());
    assert!(normalized(Source::Nuxt, event)?.text_line(1).ends_with(concat!(
        r"WARNING [frontend.render] password=fixture-value：请求失败\r\nAuthorization: Bearer fixture-token | at /home/fixture/private.ts",
        "\n"
    )));
    Ok(())
}

#[test]
fn oversized_multibyte_message_keeps_one_safe_line() -> io::Result<()> {
    // 四字节字符落在限长边界上时不能切开编码。
    let event = Event::unlocated(Level::Info, ("core", "payload"), &"数据🙂".repeat(32_768));
    let line = normalized(Source::Rust, event)?.text_line(1);
    assert!(line.ends_with("[TRUNCATED]\n"));
    assert!(line.len() <= format::MAX_EVENT_BYTES);
    Ok(())
}

#[test]
fn malformed_and_truncated_frames_produce_distinct_results() -> io::Result<()> {
    // 单条坏事件不能破坏下一次读取的帧边界。
    // 缺少换行则不同：关闭时不能再把残片交给业务处理。
    let logger = Logger::terminal(Policy::default());
    let mut replies = Vec::new();
    // 完整但不可解析的 JSON 不终止连接；截断的物理帧则不能继续读。
    logger.serve(b"{\n".as_slice(), &mut replies)?;
    assert!(replies.ends_with(b"invalid event\n"));
    let error = logger.serve(b"{".as_slice(), Vec::new()).unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    let over_limit = vec![b'x'; 65537];
    assert!(logger.serve(over_limit.as_slice(), Vec::new()).is_err());
    Ok(())
}
