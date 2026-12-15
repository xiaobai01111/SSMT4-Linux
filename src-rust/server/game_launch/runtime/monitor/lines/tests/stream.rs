//! 多条管道复用同一个限流器，每条流的字节和栈帧保持独立。
use super::*;

#[test]
fn handles_split_utf8_and_discards_terminal_and_oversized_payloads() {
    let mut sink = Sink::default();
    let mut source = Lines::new("application.stdout");
    let driver = "[Vulkan Loader] INFO: Opening /usr/share/驱动/gpu.json";
    let text = format!("\x1b[31m{driver}\x1b[0m\n  at main (launcher.js:12:3)\n  Profile loaded: /game/user settings.ini\n");
    // 切分落在中文字符中间。后续栈帧应归于驱动输出。
    let split = text.find('驱').unwrap() + 1;
    source.chunk(&text.as_bytes()[..split], &mut sink);
    source.chunk(&text.as_bytes()[split..], &mut sink);
    // OSC 跨越三行，后续文本应直到 BEL 才恢复。
    source.chunk(b"\x1b]8;;https://terminal.invalid\nterminal payload\n\x07\n", &mut sink);
    source.chunk(&[0, 1, 2, 10, 255, 10, 255, 255, 255, 255, 10], &mut sink);
    source.chunk(&[b'x'; 8192], &mut sink);
    source.chunk(b"\nlast partial", &mut sink);
    source.finish(&mut sink);
    // 超长行全部丢弃，未终止尾行仍然可读。
    let records = &sink.events;
    let messages: Vec<_> = records.iter().map(|event| event["message"].as_str().unwrap()).collect();
    assert_eq!(messages, [driver, "  Profile loaded: /game/user settings.ini", "�", "last partial"]);
    assert_eq!(sink.events[0]["stack"], "  at main (launcher.js:12:3)");
    assert_eq!(sink.discarded, 6);
}

#[test]
fn winedbg_stacks_remain_local_to_their_stream() {
    let mut sink = Sink::default();
    let mut stdout = Lines::new("application.stdout");
    let mut stderr = Lines::new("application.stderr");
    // 异常和调试器输出分别来自两条管道，不共享挂起事件。
    stderr.chunk(b"wine: Unhandled page fault\nRegister dump:\n", &mut sink);
    stdout.chunk(b"Backtrace:\n=>0 0x121c in safe.dll (+0x121c)\n  1 0x2222 in /home/player/private.dll\n", &mut sink);
    stdout.chunk(b"  2 0x3333 in engine!RenderFrame\n  3 0x4444 in other.dll\n  4 0x5555 invalid\x01frame\n", &mut sink);
    stdout.chunk(format!("  5 0x6666 {}\n", "x".repeat(2048)).as_bytes(), &mut sink);
    stderr.finish(&mut sink);
    stdout.finish(&mut sink);
    let fault = &sink.events[0];
    assert_eq!(fault["event"], "runtime_crash");
    assert!(fault.pointer("/stack").is_none());
    // 两个坏帧仍占据可见位置，但不交付二进制或截断内容。
    let trace = &sink.events[2];
    let expected = concat!(
        "=>0 0x121c in safe.dll (+0x121c)\n  1 0x2222 in /home/player/private.dll\n",
        "  2 0x3333 in engine!RenderFrame\n  3 0x4444 in other.dll\n[DISCARDED]\n[DISCARDED]"
    );
    assert_eq!(trace["event"], "stack_reported");
    assert_eq!(trace["fields"]["stream"], "application.stdout");
    assert_eq!(trace["stack"], expected);
}

#[test]
fn independent_traces_have_separate_budgets_and_a_flush_deadline() {
    let mut sink = Sink::default();
    let mut source = Lines::new("application.stdout");
    // 无显式标题的零号帧仍可开启新栈，第二个零号帧与前一个分离。
    source.chunk(b"=>0 0x1234 in first.dll\n=>0 0x2345 in second.dll\n", &mut sink);
    assert_eq!(sink.events[0]["stack"], "=>0 0x1234 in first.dll");
    source.chunk(format!("  1 0x3456 {}\n", "x".repeat(2030)).as_bytes(), &mut sink);
    assert!(sink.incomplete);
    // 直接将起点前移，避免依赖墙钟等待。
    source.queued = Some(Instant::now() - FLUSH_AFTER);
    source.flush_due(&mut sink);
    assert_eq!(sink.records, 2);
    assert_eq!(sink.events[1]["stack"], "=>0 0x2345 in second.dll");
    source.finish(&mut sink);
    assert_eq!(sink.records, 2);
}
