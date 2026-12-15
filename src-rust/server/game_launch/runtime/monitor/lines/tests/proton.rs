//! 首部证据必须来自文件开头，且只允许比对能无歧义解码的参数。
use super::*;

const START: &str = "======================\nProton: 1730000000 proton-9.0-4\n";

#[test]
fn incomplete_or_untrusted_headers_cannot_prove_a_match() {
    let plan = json!({"env":{"WINEDEBUG":"debug","WINEDLLOVERRIDES":"x\ny"}});
    let mut source = Lines::proton(&plan);
    let mut sink = Sink::default();
    source.chunk(START.as_bytes(), &mut sink);
    // 物理换行、损坏字节和 EOF 残行不能确证真实的交付值。
    source.chunk(b"Effective WINEDLLOVERRIDES: x\nCommand: ['\xff']\nEffective WINEDEBUG: debug", &mut sink);
    source.finish(&mut sink);
    assert_eq!(sink.events[1]["fields"]["reportedBuild"], "1730000000 proton-9.0-4");
    assert_eq!(sink.records, 5);
    for row in &sink.events[2..] {
        assert_eq!(row["fields"]["comparison"], "unknown");
        assert!(row["cause"].is_string());
    }
    // 正文、自报缺口、空洞后的首残行均无权恢复首部解析。
    let mut source = Lines::proton(&plan);
    let mut sink = Sink::default();
    source.chunk(START.as_bytes(), &mut sink);
    source.skip(false, &mut sink);
    source.chunk(b"partial\nEffective WINEDEBUG: debug\n", &mut sink);
    source.finish(&mut sink);
    assert_eq!(sink.records, 3);
    assert_eq!(sink.events[2]["module"], "application.native");
}

#[test]
fn python_repr_only_accepts_a_bounded_literal_list() {
    let plan = json!({"windowsArgv":["A0","中","😀","\t\n"]});
    // 转义有确定的宽度，紧随转义的普通数字不能被吞掉。
    let valid = r"['\x410','\u4e2d','\U0001f600','\t\n']";
    let too_many = format!("[{}]", "'x',".repeat(129));
    for (list, comparison) in [
        (valid, "match"),
        ("['bad']", "different"),
        ("['a' 'b']", "unknown"),
        ("[expression()]", "unknown"),
        (r"['\U00110000']", "unknown"),
        (r"['\k']", "unknown"),
        (&too_many, "unknown"),
    ] {
        let mut sink = Sink::default();
        let mut source = Lines::proton(&plan);
        // 重复自报可显示正文，不能覆盖首个判断。
        source.chunk(format!("{START}Command: {list}\nCommand: []\n").as_bytes(), &mut sink);
        source.finish(&mut sink);
        let fields = &sink.events[2]["fields"];
        assert_eq!(fields["comparison"], comparison, "{list}");
        assert_eq!(sink.events[3]["module"], "application.native");
    }
}
