//! 镜像失败和可信身份验证使用同一个任务传输入口及实际回环服务器。

use super::super::super::ChunkManifest;
use super::{
    Client, RetryBudget, TransferError, TransferOptions, TransferRequest,
    fixture::{Bytes, Server, expected},
    resume::existing,
};
use sha2::{Digest, Sha256};
use std::fs;

/// 夹具默认在第二个 4096 字节块的起点制造错误字节。
const WIDTH: usize = 4096;
const LENGTH: usize = 65537;

#[test]
fn never_mixes_equal_etags_from_different_mirrors_without_hashes() {
    // URL 过期后同标签的不同内容仍要求新暂存。
    // 旧代留下首尾范围，不能因标签相等而跳过。
    let server = Server::start(
        r#"{
        "/expired":[{"status":403,"repeat":true}],
        "/different":[{"variant":"B","block_size":0,"etag":"\"fixture-A\"","repeat":true}]
    }"#,
    );
    let urls = [server.http("/expired?credential=local"), server.http("/different")];
    let mut sink = existing(&urls[0]);
    assert_eq!(download((&urls, None), &mut sink).unwrap(), LENGTH as u64);
    // 两份内容长度与标签都一样，但第零字节不同。新来源必须完成独立的新代。
    let mut mirror = expected(LENGTH);
    mirror[0] ^= 255;
    assert_eq!(sink.restarts, 1);
    assert_eq!(sink.data, mirror);
    assert!(requests(&server).contains(r#""source": "/different", "method": "GET", "range": "bytes=0-4095""#));
}

#[test]
fn skips_trusted_old_chunks_and_rejects_a_dishonest_mirror() {
    // 先失效，再遇到会混淆版本的镜像，最后使用没有标签但正确的服务器。
    // 各源的初次探测可能成功，只有完整块经 SHA-256 验证才能接受。
    let server = Server::start(
        r#"{
        "/old":[{"status":410,"repeat":true}],
        "/dishonest":[{"variant":"B","etag":"\"fixture-A\"","repeat":true}],
        "/good":[{"etag":null,"repeat":true}]
    }"#,
    );
    let urls = [server.http("/old"), server.http("/dishonest"), server.http("/good")];
    let manifest = trusted(LENGTH, WIDTH);
    let mut sink = existing(&urls[0]);
    let result = download((&urls, Some(&manifest)), &mut sink);
    assert_eq!(result.unwrap(), LENGTH as u64);
    assert_eq!(sink.data, expected(LENGTH));
    assert_eq!(sink.restarts, 0);
    // 末块与首块来自旧文件，成功的镜像只请求尚缺的完整块。
    let history = requests(&server);
    for line in history.lines().filter(|line| line.contains(r#""source": "/good""#)) {
        assert!(!line.contains("bytes=0-4095"));
        assert!(!line.contains("bytes=65536-65536"));
    }
}

#[test]
fn validates_chunks_when_new_source_ignores_range() {
    // 无法定位的服务器仍须逐块校验，分块传输头也不能改变校验对象。
    let server = Server::start(
        r#"{
        "/bad":[{"range":false,"variant":"B","repeat":true}],
        "/good":[{"range":false,"framing":"chunked","repeat":true}]
    }"#,
    );
    let urls = [server.http("/bad"), server.http("/good")];
    let chunks = trusted(LENGTH, WIDTH);
    let mut sink = Bytes::default();
    // 对顺序流先验证块再逐块交付。已验证前缀也不会与未定位的新顺序流拼接。
    assert_artifact(download((&urls, Some(&chunks)), &mut sink), &sink, LENGTH);
    assert_eq!(sink.restarts, 1);
    assert!(sink.chunks.is_empty());
}

#[test]
fn verifies_a_wide_manifest_block_with_only_sequential_requests() {
    // 宽度超过工人的私有分段上限，但实际内容仍有一个完整宽块。
    let manifest = trusted(super::super::MAX_BLOCK_BYTES + 14, super::super::MAX_BLOCK_BYTES + 1);
    let length = manifest.length as usize;
    let script = format!(r#"{{"/wide":[{{"size":{length},"repeat":true}}]}}"#);
    let server = Server::start(&script);
    let urls = [server.http("/wide")];
    let mut sink = Bytes::default();
    // 多连接仍不分派超内存块，固定缓冲逐段装入仅由任务持有的暂存。
    let result = download((&urls, Some(&manifest)), &mut sink);
    assert_artifact(result, &sink, length);
    assert!(requests(&server).contains(r#""range": null"#));
    assert!(sink.chunks.is_empty());
}

#[test]
fn exhaustion_reports_each_sanitized_failure() {
    // 首个签名 URL 的凭据不得随失败泄露，序号已足以区分源。
    let server = Server::start(
        r#"{
        "/forbidden":[{"status":403}],
        "/missing":[{"status":404}]
    }"#,
    );
    let urls = [server.http("/forbidden?key=temporary"), server.http("/missing")];
    let err = download((&urls, None), &mut Bytes::default()).unwrap_err();
    let TransferError::SourcesExhausted(all) = &err else { panic!("缺少逐源失败") };
    assert_eq!(all.len(), 2);
    // 即使聚合多个原因，仍应能定位两个状态码。
    let diagnostic = err.to_string();
    assert!(diagnostic.contains("403"));
    assert!(diagnostic.contains("404"));
    assert!(!diagnostic.contains("temporary"));
}

/// 传输器与测试都对同一公开清单布局操作，测试哈希独立于接收数据。
fn trusted(length: usize, width: usize) -> ChunkManifest {
    let data = expected(length);
    let hashes = data.chunks(width).map(|block| Sha256::digest(block).into()).collect();
    ChunkManifest { length: length as u64, chunk_size: width as u32, hashes }
}

/// 测试共享同一任务预算和接收器，不在来源失败后创建新任务。
fn download(input: (&[String], Option<&ChunkManifest>), sink: &mut Bytes) -> Result<u64, TransferError> {
    let (sources, chunks) = input;
    let request = TransferRequest {
        sources,
        options: &TransferOptions { lanes: 4, chunk_size: WIDTH },
        retry: &RetryBudget::default(),
        chunks,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    Client::new()?.transfer(request, sink, &|| false)
}

/// 检验请求头，区分确实跳过旧块与最后写入时覆盖旧数据。
fn requests(server: &Server) -> String {
    let history = fs::read_to_string(server.path("requests.jsonl"));
    history.expect("读取来源请求记录")
}

/// 完整输出须含正确长度及参考序列的全部数据。
fn assert_artifact(result: Result<u64, TransferError>, sink: &Bytes, length: usize) {
    assert_eq!(result.unwrap(), length as u64);
    assert_eq!(sink.data, expected(length));
}
