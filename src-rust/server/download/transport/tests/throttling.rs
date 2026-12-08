//! 实际下载测量端到端耗时和字节结果，虚拟时间用例另验证精确令牌边界。

use super::super::{
    TransferEvent,
    rate_limit::{GlobalLimiter, TaskLimiter},
};
use super::{
    Client, RetryBudget, Stop, TransferError, TransferOptions, TransferRequest,
    fixture::{Bytes, Server, expected},
};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

/// 用标准二进制单位设置测试配额，接口实际接受字节每秒。
const KIB: usize = 1024;

#[test]
fn two_network_tasks_share_one_global_limit() {
    // 两个短文件同时就绪时不能各自得到一份全局突发。
    let server = Server::start(
        r#"{
        "/first":[{"size":16384}], "/second":[{"size":16384}]
    }"#,
    );
    let limiter = GlobalLimiter::new(16 * KIB as u64);
    let client = Client::new().unwrap();
    let sources = (server.http("/first"), server.http("/second"));
    let start = Instant::now();
    // 两个请求独立取得任务桶，但都借用同一个服务级限速器。
    let not_stopped = || false;
    let first_job = || download(&client, (&sources.0, &limiter.task(0)), (&not_stopped, None));
    thread::scope(|scope| {
        let first = scope.spawn(first_job);
        let second = download(&client, (&sources.1, &limiter.task(0)), (&not_stopped, None));
        assert_eq!(first.join().unwrap().unwrap().data, expected(16 * KIB));
        assert_eq!(second.unwrap().data, expected(16 * KIB));
    });
    // 32 KiB 共享 4 KiB 突发，至少需要补充 28 KiB。给线程调度留有余量。
    assert!(start.elapsed() >= Duration::from_millis(1650));
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[test]
fn waits_for_local_tokens_outside_the_network_deadline() {
    // 关闭全局限制以独立检验任务层。
    let server = Server::start(r#"{"/file":[{"size":24576}]}"#);
    let client = Client::configured(crate::download::Limits { network_timeout_seconds: 2, ..Default::default() });
    let task = GlobalLimiter::new(0).task(8 * KIB as u64);
    let start = Instant::now();
    // 该任务的耗时长于单次套接字读取的 2 秒时限，但不能被报成网络超时。
    let result = download(&client, (&server.http("/file"), &task), (&|| false, None));
    assert_eq!(result.unwrap().data, expected(24 * KIB));
    assert!(start.elapsed() >= Duration::from_millis(2600));
    assert!(start.elapsed() < Duration::from_secs(6));
}

#[test]
fn cancelling_a_token_wait_unblocks_without_another_body_read() {
    // 1 B/s 没有自旋，观察线程可以在耗尽正文前取消。
    let server = Server::start(r#"{"/file":[{"size":8192}]}"#);
    let task = GlobalLimiter::new(0).task(1);
    let client = Client::new().unwrap();
    let stop = AtomicBool::new(false);
    let (noticed, observing) = mpsc::channel();
    let first_body = |event| {
        if matches!(event, TransferEvent::Received { .. }) {
            let delivered = noticed.send(());
            delivered.expect("通知观察者正文已预读");
        }
    };
    let url = server.http("/file");
    // 取消从控制线程发出。预读后无需等待下一次真实套接字读取才能退出。
    let interrupted = || stop.load(Ordering::Acquire);
    let job = || download(&client, (&url, &task), (&interrupted, Some(&first_body)));
    thread::scope(|scope| {
        let work = scope.spawn(job);
        observing.recv_timeout(Duration::from_secs(3)).unwrap();
        let cutoff = Instant::now();
        stop.store(true, Ordering::Release);
        // 下一字节要等约一秒，停止不能等到令牌补充。
        assert!(matches!(work.join().unwrap(), Err(TransferError::Stopped)));
        assert!(cutoff.elapsed() < Duration::from_millis(600));
    });
}

fn download(
    client: &Client,
    source: (&str, &TaskLimiter),
    control: (&Stop<'_>, Option<&super::super::received::Observer<'_>>),
) -> Result<Bytes, TransferError> {
    // 测量的是同一 TransferRequest 的实际读取和文件交付，不是单独的等待函数。
    let mut sink = Bytes::default();
    let request = TransferRequest {
        sources: &[source.0.to_owned()],
        options: &TransferOptions::default(),
        retry: &RetryBudget::default(),
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: control.1,
        limiter: Some(source.1),
    };
    client.transfer(request, &mut sink, control.0)?;
    Ok(sink)
}
