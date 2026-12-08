//! 真实服务器同时产生固定分块、末尾短块和忽略 Range 的顺序流。

use super::http_fixture::Fixture;
use super::*;
use sha2::{Digest, Sha256};
use std::fs;

#[test]
fn segmented_stream_and_range_fallback_produce_identical_sha256() -> Result<(), Box<dyn std::error::Error>> {
    let plan = r#"{
      "/multi":[{"size":2097153,"repeat":true}],
      "/single":[{"size":2097153,"range":false,"repeat":true}],
      "/fallback":[{"match":{"Range":"bytes=0-0"},"size":2097153},{"size":2097153,"range":false,"repeat":true}]
    }"#;
    let fx = Fixture::new(plan)?;
    let manager = DownloadManager::for_test(Limits::default())?;
    // 参考字节由调用端生成，不从任何被测源取得期望数据。
    let bytes: Vec<u8> = (0..2097153u64).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    let digest = Sha256::digest(&bytes);
    // 选取 2 MiB 加一个字节，同时覆盖整块、跨块与最后一个字节。
    for (name, connections) in [("multi", 3), ("single", 1), ("fallback", 3)] {
        let target = fx.path(name);
        let mut spec = DownloadSpec::new(fx.url(0, &format!("/{name}")), &target);
        spec.connections = Some(connections);
        assert_eq!(manager.download(spec)?.0, 2097153);
        let data = fs::read(target)?;
        assert_eq!(Sha256::digest(&data), digest);
        assert_eq!(data, bytes);
    }
    // 服务端实际收到的 Range 可以区分真分段与悄悄退回单连接。
    let log = fs::read_to_string(fx.path("requests.jsonl"))?;
    // 最后一片只有一个字节，验证网络末端是包含端点，并且条件以本代强 ETag 为准。
    assert!(log.contains("bytes=2097152-2097152"), "{log}");
    assert!(log.contains("fixture-A"), "{log}");
    Ok(())
}

#[test]
fn bad_content_range_leaves_no_visible_output() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/bad":[{"match":{"Range":"bytes=0-0"},"headers":[["Content-Range","bytes 1-1/65537"]],"repeat":true}]}"#)?;
    // 探测错位时，任何路径都不能公布这个响应中的数据。
    let path = fx.path("uncertain");
    let mut spec = DownloadSpec::new(fx.url(0, "/bad"), &path);
    spec.connections = Some(3);
    assert!(DownloadManager::for_test(Limits::default())?.download(spec).is_err());
    assert!(!path.exists());
    Ok(())
}

#[test]
fn fixed_source_rejects_unbounded_or_unauthenticated_members() {
    let mut spec = DownloadSpec::new("https://example.test/pack", "/tmp/member");
    spec.expected_length = Some(2);
    spec.md5 = Some([0; 16]);
    spec.source_range = Some(SourceRange { start: 8, total: 10 });
    assert_eq!(spec.clone().validated().unwrap().connections, Some(1));
    for (length, start, total) in [(None, 8, 10), (Some(0), 8, 10), (Some(2), 9, 10), (Some(2), u64::MAX, 10), (Some(2), 8, 1 << 63)] {
        let mut bad = spec.clone();
        bad.expected_length = length;
        bad.source_range = Some(SourceRange { start, total });
        assert!(bad.validated().is_err(), "{length:?} at {start}/{total}");
    }
    spec.md5 = None;
    assert!(spec.validated().is_err());
}
