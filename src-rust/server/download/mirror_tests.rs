//! 不同 URL 即使使用相同长度和 ETag，也只有调用方的分块清单允许跨源拼接。

use super::{http_fixture::Fixture, *};
use sha2::{Digest, Sha256};
use std::fs;

/// 来源顺序由测试显式给出。不同路由代表独立内容身份，即使由同一测试服务器承载。
fn pair(fx: &Fixture, routes: (&str, &str), leaf: &str) -> DownloadSpec {
    let mut spec = DownloadSpec::new(fx.url(0, routes.0), fx.path(leaf));
    spec.sources.push(fx.url(0, routes.1));
    spec
}

#[test]
fn a_failed_source_restarts_on_the_other_representation() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/a":[{"status":404,"repeat":true}],"/b":[{"variant":"B","etag":"\"fixture-A\"","repeat":true}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    let spec = pair(&fx, ("/a", "/b"), "complete");
    service.download(spec)?;
    // B 与 A 同名同长且使用相同标签，结果只能来自被采用的整份表示。
    let data = fs::read(fx.path("complete"))?;
    let expected: Vec<u8> = (0..65537)
        .map(|n| {
            let b = ((n * 31 + 7) % 251) as u8;
            if n == 4096 { b ^ 255 } else { b }
        })
        .collect();
    assert_eq!(data, expected);
    // 服务仍保存历史快照，快照不应让已发布的数据文件一直被进程打开。
    let leaked = fs::read_dir("/proc/self/fd")?
        .filter_map(Result::ok)
        .filter_map(|fd| fs::read_link(fd.path()).ok())
        .any(|file| file == fx.path("complete"));
    assert!(!leaked);
    // 确认服务端确实收到两个来源的请求。
    let requests = fs::read_to_string(fx.path("requests.jsonl"))?;
    assert!(requests.contains("/a") && requests.contains("/b"));
    Ok(())
}

#[test]
fn different_mirror_bytes_cannot_satisfy_the_trusted_manifest() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/bad":[{"variant":"B","size":8193,"repeat":true}],"/good":[{"size":8193,"repeat":true}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    let bytes: Vec<u8> = (0..8193).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    // 两个正规块和一个短尾块各有独立的外部摘要。
    let hashes = bytes.chunks(4096).map(|part| Sha256::digest(part).into()).collect();
    let mut spec = pair(&fx, ("/bad", "/good"), "clean");
    spec.chunks = Some(ChunkManifest { length: 8193, chunk_size: 4096, hashes });
    // 读取稳定回执，验证对外完整性结论还需与实际发布字节一致。
    let id = service.submit(spec)?;
    let completion = service.wait(id)?;
    assert_eq!(completion.integrity, Some(Integrity::Verified));
    let data = fs::read(fx.path("clean"))?;
    assert_eq!(data, bytes);
    Ok(())
}

#[test]
fn all_sources_fail_without_exposing_query_tokens() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/one":[{"status":403,"repeat":true}],"/two":[{"status":404,"repeat":true}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    // 来源查询必须发送给真实服务端，但对用户返回的汇总只含定位所需的序号和失败原因。
    let spec = pair(&fx, ("/one?sig=private-value", "/two?token=another-secret"), "absent");
    let outcome = service.download(spec).unwrap_err().to_string();
    assert!(outcome.contains("403") && outcome.contains("404"), "{outcome}");
    assert!(!outcome.contains("private-value") && !outcome.contains("another-secret"));
    // 两个来源都失败后，在调用方的目标卷上仍没有最终文件。
    assert!(!fx.path("absent").exists());
    Ok(())
}

/// 已知 Content-Length 和仅以分帧表示结束的短源都应该让正确镜像得到机会。
#[test]
fn rejects_an_incorrect_source_length_and_tries_the_next_mirror() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(
        r#"{"/short":[{"size":2,"range":false,"repeat":true}],"/chunked":[{"size":2,"framing":"chunked","range":false,"repeat":true}],"/valid":[{"size":7,"repeat":true}]}"#,
    )?;
    let manager = DownloadManager::for_test(Limits::default())?;
    for (route, leaf) in [("/short", "known"), ("/chunked", "unknown")] {
        let mut spec = pair(&fx, (route, "/valid"), leaf);
        // 长度等同于调用方提供的独立约束，在某一路由上未满足并非磁盘失败。
        spec.expected_length = Some(7);
        spec.connections = Some(1);
        assert_eq!(manager.download(spec)?, (7, Integrity::Unverified));
        let data = fs::read(fx.path(leaf))?;
        assert_eq!(data, [7, 38, 69, 100, 131, 162, 193]);
    }
    Ok(())
}
