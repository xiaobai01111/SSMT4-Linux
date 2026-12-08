//! 实际分段请求必须可并发，到达时无重叠，并且与顺序下载产生同一字节序列。

use super::super::super::SourceRange;
use super::super::TransferEvent;
use super::{
    Client, RetryBudget, TransferError, TransferOptions, TransferRequest,
    fixture::{Bytes, Server, expected},
};
use std::{
    fs,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

/// 使用整齐的小块，既可同时收到多个请求，也能明确构造 1 字节尾块。
const BLOCK: usize = 4096;

/// 测试必须通过真实分段入口，不能直接调用协议解析器代替网络。
fn ranged(client: &Client, url: &str, sink: &mut Bytes) -> Result<u64, TransferError> {
    let options = TransferOptions { lanes: 4, chunk_size: BLOCK };
    client.transfer(
        TransferRequest {
            sources: &[url.to_owned()],
            options: &options,
            retry: &RetryBudget::new(12),
            chunks: None,
            expected_length: None,
            source_range: None,
            observer: None,
            limiter: None,
        },
        sink,
        &|| false,
    )
}

#[test]
fn sends_distinct_ranges_concurrently_and_covers_the_tail() {
    // 每个段的响应屏障各自独立，其中一个未完成时允许另一个通过。
    // 探测不触发任一屏障，只读取第一个字节确认区间能力。
    let mut server = Server::start(
        r#"{
        "/file": [
            {"match":{"Range":"bytes=0-4095"}, "gate_body":[0,"first"]},
            {"match":{"Range":"bytes=4096-8191"}, "gate_body":[0,"second"]}
        ]
    }"#,
    );
    let client = Client::new().unwrap();
    let url = server.http("/file");
    let mut sink = Bytes::default();
    thread::scope(|scope| {
        let work = scope.spawn(|| ranged(&client, &url, &mut sink));
        // 两个区间都阻塞在服务端，证明不是以单连接完成后再开始下一段。
        server.wait_for("first.reached");
        server.wait_for("second.reached");
        let first = fs::write(server.path("first.release"), b"");
        first.unwrap();
        let second = fs::write(server.path("second.release"), b"");
        second.unwrap();
        assert_eq!(work.join().unwrap().unwrap(), 65537);
    });
    // 单连接和并发连接在同一源下载的最终字节须完全一致。
    assert_eq!(sink.data, super::download(&client, &url).unwrap().data);
    assert_coverage(&mut sink);
    let logfile = fs::read_to_string(server.path("requests.jsonl"));
    let logfile = logfile.unwrap();
    // 日志同时核对探测和尾块，观察 If-Range 只用于真正的段。
    assert!(logfile.contains(r#""range": "bytes=0-0", "if_range": null"#));
    assert!(logfile.contains(r#""range": "bytes=65536-65536", "if_range": "\"fixture-A\"""#));
}

fn assert_coverage(sink: &mut Bytes) {
    sink.chunks.sort_unstable();
    // 包括 1 字节末块，写入回调的区间必须完整且互不覆盖。
    let plan: Vec<_> = (0..65537).step_by(BLOCK).map(|start| (start, (start + BLOCK).min(65537))).collect();
    let actual: Vec<_> = sink.chunks.iter().map(|&(a, b)| (a as usize, b as usize)).collect();
    assert_eq!(actual, plan);
}

#[test]
fn missing_or_weak_identity_and_ignored_ranges_use_one_stream() {
    // 没有强标签、未知总长或空文件都不足以开始拼接。
    // 忽略探测的 200 则直接使用完整响应，避免再下载一次。
    let server = Server::start(
        r#"{
        "/ignored":[{"range":false}],
        "/weak":[{"etag":"W/\"fixture-A\"","repeat":true}],
        "/zero":[{"size":0,"repeat":true}],
        "/unknown":[{"match":{"Range":"bytes=0-0"},"headers":[["Content-Range","bytes 0-0/*"]]}]
    }"#,
    );
    let client = Client::new().unwrap();
    for (route, size) in [("/ignored", 65537), ("/weak", 65537), ("/zero", 0), ("/unknown", 65537)] {
        let mut sink = Bytes::default();
        let length = ranged(&client, &server.http(route), &mut sink);
        assert_eq!(length.unwrap(), size as u64);
        assert_eq!(sink.data, expected(size));
        assert!(sink.chunks.is_empty());
    }
}

#[test]
fn discards_the_old_stage_if_a_segment_ceases_to_match() {
    // 测试在中间块切换表示。新表示的修改字节恰位于旧块边界。
    // 第二条路由专门模拟原有长度变化导致的 416。
    let server = Server::start(
        r#"{
        "/changed":[
            {"match":{"Range":"bytes=4096-8191"},"variant":"B"},
            {"match":{"Range":null},"variant":"B"}
        ],
        "/unsatisfied":[
            {"match":{"Range":"bytes=4096-8191"},"status":416,"headers":[["Content-Range","bytes */4096"]]},
            {"match":{"Range":null},"variant":"B"}
        ]
    }"#,
    );
    let client = Client::new().unwrap();
    for route in ["/changed", "/unsatisfied"] {
        let mut sink = Bytes::default();
        assert_eq!(ranged(&client, &server.http(route), &mut sink).unwrap(), 65537);
        // 两种响应都必须等待旧工人退出并切换代；B 和 A 等长但内容不同。
        let mut variant_b = expected(65537);
        variant_b[BLOCK] ^= 255;
        assert_eq!(sink.data, variant_b);
        assert_eq!(sink.restarts, 1);
        assert!(sink.chunks.is_empty());
    }
}

#[test]
fn rejects_bad_range_headers_and_incomplete_ranges() {
    // 首次探测都合法，故障只影响同一中间块，其他工人仍可收到合法数据。
    // 覆盖偏移/总长/声明长度错误，以及合法的头配不完整的正文。
    let server = Server::start(
        r#"{
        "/offset":[{"match":{"Range":"bytes=4096-8191"},"headers":[["Content-Range","bytes 4097-8192/65537"]]}],
        "/total":[{"match":{"Range":"bytes=4096-8191"},"headers":[["Content-Range","bytes 4096-8191/65538"]]}],
        "/length":[{"match":{"Range":"bytes=4096-8191"},"headers":[["Content-Length","4097"]]}],
        "/multipart":[{"match":{"Range":"bytes=4096-8191"},"headers":[["Content-Type","multipart/byteranges; boundary=a"]]}],
        "/short":[{"match":{"Range":"bytes=4096-8191"},"short":100}],
        "/chunked":[{"match":{"Range":"bytes=4096-8191"},"framing":"broken-chunked"}]
    }"#,
    );
    let client = Client::new().unwrap();
    for route in ["/offset", "/total", "/length", "/multipart", "/short", "/chunked"] {
        let mut sink = Bytes::default();
        let failure = ranged(&client, &server.http(route), &mut sink);
        assert!(failure.is_err(), "{route}: {failure:?}");
        // 不能以续读已开始的缓冲或切换到顺序流掩盖非法分段。
        assert!(!sink.chunks.iter().any(|range| range.0 == BLOCK as u64));
        assert_eq!(sink.restarts, 0);
    }
}

#[test]
fn fixed_member_only_reads_the_exact_range_across_mirrors() {
    let server = Server::start(
        r#"{
        "/ignored":[{"size":100,"range":false}],
        "/wrong-total":[{"size":100,"headers":[["Content-Range","bytes 41-59/101"]]}],
        "/member":[{"size":100,"framing":"chunked","etag":null}]
    }"#,
    );
    let received = AtomicUsize::new(0);
    let report = |event| {
        if let TransferEvent::Received { bytes, .. } = event {
            received.fetch_add(bytes, Ordering::Relaxed);
        }
    };
    let request = TransferRequest {
        sources: &[server.http("/ignored"), server.http("/wrong-total"), server.http("/member")],
        options: &TransferOptions::default(),
        retry: &RetryBudget::default(),
        chunks: None,
        expected_length: Some(19),
        source_range: Some(SourceRange { start: 41, total: 100 }),
        observer: Some(&report),
        limiter: None,
    };
    let mut sink = Bytes::default();
    assert_eq!(Client::new().unwrap().transfer(request, &mut sink, &|| false).unwrap(), 19);
    // 错误响应不打开正文，即使不带长度头，合法成员仍须精确结束。
    assert_eq!(received.load(Ordering::Relaxed), 19);
    assert_eq!(sink.data, expected(60)[41..]);
    let log = fs::read_to_string(server.path("requests.jsonl")).unwrap();
    let requests = log.lines().filter(|line| line.contains(r#""event": "request""#));
    let expected = ["/ignored", "/wrong-total", "/member"];
    assert_eq!(requests.clone().count(), expected.len(), "{log}");
    for (line, route) in requests.zip(expected) {
        let request = format!(r#""source": "{route}", "method": "GET", "range": "bytes=41-59", "if_range": null"#);
        assert!(line.contains(&request), "{line}");
    }
}
