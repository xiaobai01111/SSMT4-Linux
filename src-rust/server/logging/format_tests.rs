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
    // stderr 是传输来源，不足以证明游戏报告了错误。
    let event = Event::unlocated(Level::Unknown, ("application.stderr", "output"), "未标注等级");
    assert!(normalized(Source::External, event)?.text_line(1).ends_with("INFO [application.stderr] 未标注等级\n"));
    Ok(())
}

#[test]
fn diagnostic_text_hides_credentials_but_keeps_safe_fields() -> io::Result<()> {
    // 未注册的前端来源不取得日志分类权限；安全路径与诊断 ID 仍可见。
    let event = Event {
        target: Some("frontend.render.unregistered-fixture-target".into()),
        cause: Some("打开 /home/fixture/Driver 1/driver.json 失败\r\n连接已重置".into()),
        stack: Some("at https://example.test/config?to%6Ben=stack-private-fixture".into()),
        operation_id: Some("01234567-89ab-4def-8123-456789abcdef".into()),
        ..Event::unlocated(Level::Warning, ("nuxt", "console_message"), "pa\u{1b}[37mssword=fixture-value")
    };
    assert!(normalized(Source::Nuxt, event)?.text_line(1).ends_with(concat!(
        r"WARNING [frontend.render] [REDACTED]：打开 /home/fixture/Driver 1/driver.json 失败\r\n连接已重置",
        " [诊断 01234567-89ab-4def-8123-456789abcdef] | [REDACTED]\n"
    )));
    Ok(())
}

#[test]
fn invalid_diagnostic_id_does_not_hide_vulkan_path_or_reason() -> io::Result<()> {
    // 关联身份和终端控制序列都不可信，但不能误删有意义的加载失败原因。
    let event = Event {
        operation_id: Some("unlabelled-fixture-id".into()),
        cause: Some("驱动启用检查失败".into()),
        stack: Some("at /home/fixture/driver.ts\u{1b}]52;discard\u{7}".into()),
        ..Event::unlocated(
            Level::Info,
            ("graphics.vulkan.loader", "output"),
            "[Vulkan Loader] INFO: Opening /fixture/Driver 1/gpu_icd.json",
        )
    };
    assert!(normalized(Source::External, event)?.text_line(1).ends_with(
        "INFO [graphics.vulkan.loader] [Vulkan Loader] INFO: Opening /fixture/Driver 1/gpu_icd.json：驱动启用检查失败 | at /home/fixture/driver.ts\n"
    ));
    Ok(())
}

#[test]
fn shared_public_text_hides_auth_values_in_diagnostics() {
    // 键名可能编码，凭据也可能不带字段名；普通路径和无认证 URL 作为反例。
    for text in [
        "请求失败\r\nAuthorization: Bearer fixture-token",
        "git --api-key separate-fixture",
        "https://fixture-user:fixture-pass@example.test/file",
        "https://example.test/file#%73ig=fixture-signature",
        "JSON {\"fixture_token\": \"named-fixture\"}",
        "Proton: Actual token value was bare-fixture",
        "Authorization code: bare-fixture",
    ] {
        assert_eq!(public_text(text), "[REDACTED]", "{text}");
    }
    for text in ["/usr/share/Driver 1/driver.json: 权限不足", "访问 https://example.test/download?mode=retry 失败"] {
        assert_eq!(public_text(text), text);
    }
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
