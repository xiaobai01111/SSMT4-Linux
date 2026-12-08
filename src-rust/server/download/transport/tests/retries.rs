//! 用真实响应控制单元失败，检查重试门槛、服务器退避和取消。

use super::super::Stop;
use super::{
    Client, RetryBudget, Sink, TransferError, TransferOptions, TransferRequest,
    fixture::{Bytes, Server, expected},
};
use std::{
    fs, thread,
    time::{Duration, Instant},
};

/// 顺序任务每次只发一个真实请求，观察排队层可收到的结果。
fn attempt(client: &Client, request: (&str, &RetryBudget), sink: &mut Bytes) -> Result<u64, TransferError> {
    // 模拟任务调度器：单流失败的旧暂存不在再次派工时复用。
    sink.restart().unwrap();
    let options = TransferOptions::default();
    // 统计没有外部观察者时的网络流量，避免让测试回调掩盖重试时序。
    let spec = TransferRequest {
        sources: &[request.0.to_owned()],
        options: &options,
        retry: request.1,
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    client.transfer(spec, sink, &|| false)
}

#[test]
fn releases_single_stream_for_backoff_and_obeys_retry_after() {
    // 服务器只在第一次给出 429，等待直到最早期限后下一次才会成功。
    // 服务器时间比本地第一段抖动退避长，用它检验下界。
    let server = Server::start(
        r#"{
        "/file":[{"status":429,"headers":[["Retry-After","1"]]}]
    }"#,
    );
    let client = Client::new().unwrap();
    let budget = RetryBudget::default();
    let source = server.http("/file");
    let mut sink = Bytes::default();
    let start = Instant::now();
    let outcome = attempt(&client, (&source, &budget), &mut sink);
    let Err(TransferError::Backoff(wait)) = outcome else { panic!("预期首次请求结束并返回退避") };
    // 失败原因供任务记录。回到排队前，网络层不能交付响应正文。
    let earliest = wait.until;
    assert!(earliest.duration_since(start) >= Duration::from_secs(1));
    assert!(matches!(wait.cause.as_deref(), Some(TransferError::Http(http)) if http.status == 429));
    assert!(start.elapsed() < Duration::from_millis(800));

    // 调度器提前重新调用也不得产生请求或多扣预算。
    assert!(matches!(attempt(&client, (&source, &budget), &mut sink), Err(TransferError::Backoff(_))));
    assert_eq!(request_count(&server, "/file"), 1);
    assert_eq!(budget.used(), 1);
    thread::sleep(earliest.saturating_duration_since(Instant::now()));
    assert_eq!(attempt(&client, (&source, &budget), &mut sink).unwrap(), 65537);
    assert_eq!(sink.data, expected(65537));
    assert_eq!(request_count(&server, "/file"), 2);
}

#[test]
fn terminates_permanent_http_and_exhausted_task_budget_immediately() {
    // 403、404 和顺序收到的 416 不属于可重试的网络错误。
    let server = Server::start(
        r#"{
        "/denied":[{"status":403}],
        "/missing":[{"status":404}],
        "/range":[{"status":416}],
        "/unavailable":[{"status":503}]
    }"#,
    );
    let client = Client::new().unwrap();
    for (route, status) in [("/denied", 403), ("/missing", 404), ("/range", 416)] {
        let budget = RetryBudget::default();
        let result = attempt(&client, (&server.http(route), &budget), &mut Bytes::default());
        assert!(matches!(result, Err(TransferError::Http(error)) if error.status == status));
        assert_eq!(request_count(&server, route), 1);
        assert_eq!(budget.used(), 0);
    }

    // 从已用 12 的状态继续，仍未使用的单元也不能突破总预算。
    let exhausted = RetryBudget::new(12);
    let result = attempt(&client, (&server.http("/unavailable"), &exhausted), &mut Bytes::default());
    assert!(matches!(result, Err(TransferError::Exhausted(reason)) if reason.contains("503") && reason.contains("重试 0 次")));
    assert_eq!(request_count(&server, "/unavailable"), 1);
}

#[test]
fn retries_one_truncated_segment_without_reissuing_completed_neighbors() {
    // 只有二号块中断，其他工人不需要等待这个块的退避。
    let server = Server::start(
        r#"{
        "/file":[{"match":{"Range":"bytes=4096-8191"},"short":100}]
    }"#,
    );
    let client = Client::new().unwrap();
    let budget = RetryBudget::default();
    let mut sink = Bytes::default();
    assert_eq!(parallel(&client, (&server, &budget), (&mut sink, &|| false)).unwrap(), 65537);
    assert_eq!(budget.used(), 1);
    assert_eq!(sink.data, expected(65537));
    let requests = log(&server);
    // 检验发送次数而不是最终字节数，防止结果正确但重复下载邻块。
    assert_eq!(requests.matches("bytes=4096-8191").count(), 2);
    assert_eq!(requests.matches("bytes=8192-12287").count(), 1);
}

/// 每个块自动重试独立于单流排队；取消信号同时用于工作组和退避。
fn parallel(client: &Client, source: (&Server, &RetryBudget), output: (&mut Bytes, &Stop<'_>)) -> Result<u64, TransferError> {
    let (server, retry) = source;
    let options = TransferOptions { lanes: 4, chunk_size: 4096 };
    let url = server.http("/file");
    let spec = TransferRequest {
        sources: &[url],
        options: &options,
        retry,
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    client.transfer(spec, output.0, output.1)
}

/// 只统计网络服务真正收到的请求；发生短读时，回执不会污染已接受的邻块。
fn request_count(server: &Server, route: &str) -> usize {
    let requests = log(server);
    requests.lines().filter(|line| line.contains("\"event\": \"request\"") && line.contains(route)).count()
}

/// fixture 的每条网络日志由服务端独立生成。
fn log(server: &Server) -> String {
    let requests = fs::read_to_string(server.path("requests.jsonl"));
    requests.expect("读取真实传输服务日志")
}

#[test]
fn stops_after_the_per_unit_limit_even_with_task_budget_left() {
    let server = Server::start(r#"{"/file":[{"status":503,"repeat":true}]}"#);
    let client = Client::new().unwrap();
    let budget = RetryBudget::default();
    let source = server.http("/file");
    let mut sink = Bytes::default();
    // 各次结果须由服务端实际返回。前 3 次失败后由调度器按返回时间再派发。
    for _ in 0..3 {
        let outcome = attempt(&client, (&source, &budget), &mut sink);
        let Err(TransferError::Backoff(wait)) = outcome else { panic!("失败单元应可重试") };
        thread::sleep(wait.until.saturating_duration_since(Instant::now()));
    }
    let outcome = attempt(&client, (&source, &budget), &mut sink);
    assert!(matches!(outcome, Err(TransferError::Exhausted(reason)) if reason.contains("503") && reason.contains("重试 3 次")));
    assert_eq!(request_count(&server, "/file"), 4);
    // 全局还剩 9 次，停止来自单元上限，而不是任务预算耗尽。
    assert_eq!(budget.used(), 3);
}
