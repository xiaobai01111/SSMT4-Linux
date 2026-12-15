//! 使用真实 HTTP/HTTPS 验证下载入口与响应定界。

mod durable_retries;
mod fixture;
mod observations;
mod ranges;
mod resume;
mod retries;
mod sources;
mod throttling;

use self::fixture::{Bytes, Server, expected};
use super::{
    Client, Representation, RetryBudget, Sink, Stop, TransferError, TransferOptions, TransferRequest, network_error::NetworkError,
};
use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

/// 从测试入口取得声明长度及实际字节，检查传输返回值。
fn download(client: &Client, url: &str) -> Result<Bytes, TransferError> {
    let mut sink = Bytes::default();
    assert_eq!(single(client, url, (&mut sink, &|| false))?, sink.data.len() as u64);
    Ok(sink)
}

/// 保留本地场景和请求的真实网络边界。
#[test]
fn follows_local_redirect_and_reads_known_or_unknown_lengths() {
    // 相对查询保留在跳转请求，长度未知的两种定界也必须完整结束。
    // localhost 路径同时验证系统解析交接。
    let server = Server::start(
        r#"{
        "/relative":[{"status": 302,"headers":[["Location","file?reference=1"]]}],
        "/chunked":[{"framing":"chunked","size":654}],
        "/close":[{"framing":"close","size":123}],
        "/empty":[{"size":0}]
    }"#,
    );
    let client = Client::new().unwrap();
    assert_download(&client, &server.http("/relative").replace("127.0.0.1", "localhost"), (65537, Some(65537)));
    assert_download(&client, &server.http("/chunked"), (654, None));
    assert_download(&client, &server.http("/close"), (123, None));
    assert_download(&client, &server.http("/empty"), (0, Some(0)));
}

/// 用与服务端独立生成的内容核对全部实体字节。
fn assert_download(client: &Client, url: &str, expected_shape: (usize, Option<u64>)) {
    let (length, header_length) = expected_shape;
    let result = download(client, url).unwrap();
    assert_eq!(result.length, header_length);
    assert_eq!(result.data, expected(length));
}

#[test]
fn validates_tls_chain_name_and_redirect_scheme() {
    // 受信证书应成功，其他两类证书错误须在写入前失败。
    // 两个失败连接都与成功连接使用同一端口装置和网络实现。
    let server = Server::start("{}");
    let trusted = Client::with_ca(&server.ca()).unwrap();
    let default = Client::new().unwrap();
    assert_download(&trusted, &server.https("/file", true), (65537, Some(65537)));
    assert!(matches!(download(&default, &server.https("/file", true)), Err(TransferError::Network(NetworkError::Tls))));
    assert!(matches!(download(&trusted, &server.https("/file", false)), Err(TransferError::Network(NetworkError::Tls))));

    // HTTPS 到 HTTP 的 Location 即使同在本机也不能转发。
    server.set_scenario(&format!(r#"{{"/down":[{{"status":302,"headers":[["Location","{}"]]}}]}}"#, server.http("/file")));
    assert!(matches!(download(&trusted, &server.https("/down", true)), Err(TransferError::Redirect(_))));
}

#[test]
fn rejects_ambiguous_and_truncated_responses() {
    // 包括冲突定界、强制内容编码、已定界正文提前结束和异常状态。
    let server = Server::start(
        r#"{
        "/ambiguous":[{"framing":"chunked","headers":[["Content-Length","65537"]]}],
        "/duplicate":[{"headers":[["Content-Length","1"],["Content-Length","65537"]]}],
        "/compressed":[{"headers":[["Content-Encoding","gzip"]]}],
        "/short":[{"short":100}],
        "/broken":[{"framing":"broken-chunked","short":100}],
        "/missing":[{"status":404}]
    }"#,
    );
    let client = Client::new().unwrap();
    for route in ["/ambiguous", "/duplicate", "/compressed"] {
        assert!(matches!(download(&client, &server.http(route)), Err(TransferError::Protocol(_))), "{route}");
    }
    // 定长和分块连接都不能把提前断开当成合法 EOF。
    for route in ["/short", "/broken"] {
        assert!(download(&client, &server.http(route)).is_err(), "{route}");
    }
    assert!(matches!(
        download(&client, &server.http("/missing")),
        Err(TransferError::Http(failure)) if failure.status == 404
    ));
}

#[test]
fn redirect_rechecks_proxy_and_preserves_recoverable_tunnel_errors() {
    // 首跳必须直连回环服务器。第二跳让同一服务器充当拒绝 CONNECT 的代理，
    // 目标域名不需要本地解析，签名查询也不能进入错误信息。
    let server = Server::start(r#"{"/entry":[{"status":302,"headers":[["Location","https://asset.invalid/file?signature=secret"]]}]}"#);
    let client = Client::with_proxy(Default::default(), &server.http(""));
    assert_download(&client, &server.http("/file"), (65537, Some(65537)));
    let Err(error) = download(&client, &server.http("/entry")) else {
        panic!("拒绝代理隧道后不能继续下载");
    };
    assert!(matches!(error, TransferError::Proxy(_)), "{error}");
    assert!(error.recoverable());
    assert!(!error.to_string().contains("secret"));
}

#[test]
fn refuses_redirect_loops_and_unsupported_schemes() {
    // 跳转环路应耗尽有限预算；带凭据或不受支持的 URL 应立即结束。
    let server = Server::start(
        r#"{
        "/loop":[{"status":302,"headers":[["Location","/loop"]],"repeat":true}],
        "/scheme":[{"status":302,"headers":[["Location","ftp://127.0.0.1/file"]]}],
        "/auth":[{"status":302,"headers":[["Location","http://user:pass@127.0.0.1/file"]]}]
    }"#,
    );
    let client = Client::new().unwrap();
    for route in ["/loop", "/scheme", "/auth"] {
        assert!(matches!(download(&client, &server.http(route)), Err(TransferError::Redirect(_))), "{route}");
    }
}

#[test]
fn bounds_header_timeout_and_cancels_a_stalled_body() {
    // 固定延迟用于验证超时；取消场景独立使用服务器的正文屏障。
    let mut server = Server::start(
        r#"{
        "/header":[{"delay_headers_ms":4500}],
        "/body":[{"gate_body":[64,"half"]}]
    }"#,
    );
    let client = Client::configured(super::super::Limits { network_timeout_seconds: 1, ..Default::default() });
    let start = Instant::now();
    assert!(matches!(
        download(&client, &server.http("/header")),
        Err(TransferError::Exhausted(reason)) if reason.contains("等待响应头超时") && reason.contains("重试 0 次")
    ));
    assert!(start.elapsed() < Duration::from_secs(4));

    assert_interrupt(&mut server, "/body", "half.reached");
}

#[test]
fn accepts_slow_headers_and_interrupts_an_unanswered_request() {
    // 慢源超过旧的四秒总时限仍然可用；
    // 另一请求从未收到响应头，用屏障确定取消时机。
    let mut server = Server::start(
        r#"{
        "/slow":[{"range":false,"size":8,"delay_headers_ms":4500}],
        "/silent":[{"gate_headers":"silent"}]
    }"#,
    );
    let client = Client::new().unwrap();
    assert_download(&client, &server.http("/slow"), (8, Some(8)));
    assert_interrupt(&mut server, "/silent", "silent.reached");
}

/// 同样在极长时限下测试两种等待：收到正文前与收到部分正文后。
fn assert_interrupt(server: &mut Server, route: &str, gate: &str) {
    let waiting = server.http(route);
    let client = Client::configured(super::super::Limits { network_timeout_seconds: 120, ..Default::default() });
    let stop = AtomicBool::new(false);
    thread::scope(|scope| {
        let work = scope.spawn(|| single(&client, &waiting, (&mut Bytes::default(), &|| stop.load(Ordering::Acquire))));
        server.wait_for(gate);
        // 由服务端确认请求已阻塞才计时；否则快速取消可能只覆盖发起前的检查。
        let requested = Instant::now();
        stop.store(true, Ordering::Release);
        assert!(matches!(work.join().unwrap(), Err(TransferError::Stopped)));
        assert!(requested.elapsed() < Duration::from_secs(2));
    });
}

/// 真实传输在有权限错误的接收者中止，网络层保留写入错误。
struct RejectWrite;

impl Sink for RejectWrite {
    fn begin(&mut self, _: &Representation) -> io::Result<()> {
        Ok(())
    }
    fn write_at(&mut self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::PermissionDenied))
    }
    fn restart(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn preserves_sink_failure() {
    // 错误类别及原始 I/O 原因都要能交给任务层。
    let server = Server::start("{}");
    let client = Client::new().unwrap();
    assert!(matches!(
        single(&client, &server.http("/file"), (&mut RejectWrite, &|| false)),
        Err(TransferError::Write(error)) if error.kind() == io::ErrorKind::PermissionDenied
    ));
}

/// 通过同一公开传输入口运行单连接路径。
fn single(client: &Client, source: &str, output: (&mut dyn Sink, &Stop<'_>)) -> Result<u64, TransferError> {
    let (sink, stop) = output;
    // 单连接回归沿用默认选项，确保与分段共用调用入口。
    // 该组用例隔离首次响应行为，重试和来源切换由独立用例验证。
    let request = TransferRequest {
        sources: &[source.to_owned()],
        options: &TransferOptions::default(),
        retry: &RetryBudget::new(12),
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    client.transfer(request, sink, stop)
}
