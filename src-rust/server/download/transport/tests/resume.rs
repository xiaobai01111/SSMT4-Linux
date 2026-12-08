//! 首次请求即复核缺块，旧表示或无效确认记录不能导致错误拼接。

use super::{
    Client, Representation, RetryBudget, Sink, TransferOptions, TransferRequest,
    fixture::{Bytes, Server, expected},
};
use std::fs;

const WIDTH: usize = 4096;

#[test]
fn continues_at_the_first_unconfirmed_block() {
    // 故意保留首尾块之间的空洞，验证恢复不是依靠已写总字节推导偏移。
    let server = Server::start("{}");
    let url = server.http("/file");
    let client = Client::new().unwrap();
    let mut sink = existing(&url);
    resume(&client, &url, &mut sink);
    assert_eq!(sink.data, expected(65537));
    assert_eq!(sink.restarts, 0);

    // 已确认前缀和末块都不能再次出现在请求日志中。
    let history = fs::read_to_string(server.path("requests.jsonl"));
    let history = history.unwrap();
    let first = history.lines().next().unwrap();
    assert!(first.contains(r#""range": "bytes=4096-8191", "if_range": "\"fixture-A\"""#));
    for stale in ["bytes=0-0", "bytes=0-4095", "bytes=65536-65536"] {
        assert!(!history.contains(stale));
    }
}

#[test]
fn starts_fresh_after_resume_observes_a_new_entity() {
    // 源在恢复时返回新内容，失败的旧条件读不能写回原暂存。
    let server = Server::start(r#"{"/changed":[{"variant":"B","repeat":true}]}"#);
    let url = server.http("/changed");
    let client = Client::new().unwrap();
    let mut sink = existing(&url);
    resume(&client, &url, &mut sink);
    // B 和 A 的标签与内容不同但长度一致，旧代必须销毁写入资格。
    let mut replacement = expected(65537);
    replacement[WIDTH] ^= 255;
    assert_eq!(sink.data, replacement);
    assert_eq!(sink.restarts, 1);
}

fn resume(client: &Client, url: &str, sink: &mut Bytes) {
    // 单 lane 在恢复时也可以用 Range，前一次已证明该服务器支持定位。
    let options = TransferOptions { lanes: 1, chunk_size: WIDTH };
    let request = TransferRequest {
        sources: &[url.to_owned()],
        options: &options,
        retry: &RetryBudget::new(12),
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    assert_eq!(client.transfer(request, sink, &|| false).unwrap(), 65537);
}

pub(super) fn existing(url: &str) -> Bytes {
    // 模拟接收者持有已经确认且非连续的首尾块，以及被验证过的原始身份。
    let effective = url::Url::parse(url);
    let representation = Representation {
        final_url: effective.unwrap(),
        source_index: 0,
        ranges: true,
        strong_etag: Some("\"fixture-A\"".into()),
        length: Some(65537),
        chunk_size: WIDTH,
    };
    let data = expected(65537);
    let mut sink = Bytes::default();
    sink.begin(&representation).unwrap();
    sink.write_at(0, &data[..WIDTH]).unwrap();
    sink.write_at(65536, &data[65536..]).unwrap();
    sink.provide_resume = true;
    sink
}
