//! 网络字节、在途缓冲和稳定完成是不同事件，重试时按动作分别检查。

use super::super::TransferEvent;
use super::{
    Client, RetryBudget, TransferError, TransferOptions, TransferRequest,
    fixture::{Bytes, Server},
};
use std::sync::Mutex;

/// 共享计数为测试保留顺序一致的快照，并检测重复释放。
#[derive(Default)]
struct Tally {
    received: usize,
    buffered: usize,
}

impl Tally {
    /// 如果网络层重复释放，减法会在测试中抛出下溢错误。
    fn event(&mut self, event: TransferEvent) {
        match event {
            TransferEvent::Received { bytes, buffered } => {
                self.received += bytes;
                if buffered {
                    self.buffered += bytes;
                }
            }
            TransferEvent::Released { bytes } => self.buffered -= bytes,
        }
    }
}

#[test]
fn counts_probe_and_failed_body_bytes_and_only_releases_each_range_once() {
    let (download, tally) = observed(&RetryBudget::default());
    // 65,537 个完成数据之外还有一字节探测和 100 字节的失败尝试。
    assert_eq!(download.unwrap(), 65537);
    assert_eq!(tally.received, 65537 + 1 + 100);
    assert_eq!(tally.buffered, 0);
}

#[test]
fn drops_all_buffered_byte_credit_when_a_range_fails() {
    let (download, tally) = observed(&RetryBudget::new(12));
    // 失败范围及同时到达的旧块都失去写权，在途账本必须排空。
    assert!(download.is_err());
    assert!(tally.received >= 101);
    assert_eq!(tally.buffered, 0);
}

/// 测试回调与任务一样在网络工作线程同步接收事件。
fn observed(retry: &RetryBudget) -> (Result<u64, TransferError>, Tally) {
    // 两项都只中断一次同一个块，区别在于失败后是否还有可用预算。
    let server = Server::start(
        r#"{
        "/file":[{"match":{"Range":"bytes=4096-8191"},"short":100}]
    }"#,
    );
    // 并发连接能观察其它段在重读或失败回收时保留的独立字节。
    let options = TransferOptions { lanes: 4, chunk_size: 4096 };
    let tally = Mutex::new(Tally::default());
    let report = |event| tally.lock().unwrap().event(event);
    let request = TransferRequest {
        sources: &[server.http("/file")],
        options: &options,
        retry,
        observer: Some(&report),
        limiter: None,
        chunks: None,
        expected_length: None,
        source_range: None,
    };
    let client = Client::new().unwrap();
    let result = client.transfer(request, &mut Bytes::default(), &|| false);
    (result, tally.into_inner().unwrap())
}
