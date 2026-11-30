//! 验收最终文件名，而不仅验证摘要函数返回值。

use super::{http_fixture::Fixture, *};
use sha2::{Digest, Sha256};
use std::fs;

#[test]
fn final_file_requires_the_exact_caller_digest() -> Result<(), Box<dyn std::error::Error>> {
    let fx = Fixture::new(r#"{"/zero":[{"range":false,"size":0,"repeat":true}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    // 空正文允许产生确定的 SHA-256，但仍可能没有外部信任依据。
    for (leaf, digest, result) in [
        ("good", Some(Sha256::digest([]).into()), Some(Integrity::Verified)),
        ("unknown", None, Some(Integrity::Unverified)),
        ("wrong", Some([3; 32]), None),
    ] {
        let path = fx.path(leaf);
        let mut spec = DownloadSpec::new(fx.url(0, "/zero"), &path);
        spec.sha256 = digest;
        let id = service.submit(spec)?;
        let snapshot = service.wait(id)?;
        assert_eq!(snapshot.integrity, result);
        assert_eq!(path.exists(), result.is_some());
        // 摘要错误不得创建最终名，也不能报告 Completed。
        let expected = if result.is_some() { Phase::Completed } else { Phase::Failed };
        assert_eq!(snapshot.phase, expected);
    }
    Ok(())
}

#[test]
fn target_created_while_streaming_is_not_replaced_after_verification() -> Result<(), Box<dyn std::error::Error>> {
    let mut fx = Fixture::new(r#"{"/ready":[{"size":257,"range":false,"gate_body":[128,"half"]}]}"#)?;
    let service = DownloadManager::for_test(Limits::default())?;
    let path = fx.path("protected");
    let mut spec = DownloadSpec::new(fx.url(0, "/ready"), &path);
    // 在传输前按独立公式计算最终理应接受的摘要。
    let bytes: Vec<u8> = (0..257).map(|i| ((i * 31 + 7) % 251) as u8).collect();
    spec.sha256 = Some(Sha256::digest(&bytes).into());
    let id = service.submit(spec)?;
    fx.read_when_available("half.reached")?;
    // 调用者先占用目标名；随后即使摘要吻合也不得覆盖。
    let written = fs::write(&path, b"caller file");
    written?;
    fs::File::create_new(fx.path("half.release"))?;
    let snapshot = service.wait(id)?;
    assert_ne!(snapshot.phase, Phase::Completed);
    // 校验调用者原始内容，而不只验证发布调用报告错误。
    let preserved = fs::read(path)?;
    assert_eq!(preserved, b"caller file");
    Ok(())
}
