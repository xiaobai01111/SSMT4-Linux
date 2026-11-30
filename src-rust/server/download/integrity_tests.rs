//! 独立已知摘要覆盖整文件、尾分块和中止路径。

use super::*;
use std::{cell::Cell, io::Write};

// 测试的摘要独立于待验算法生成，整文件和两个块各有参考值。
const ABCDE: &str = "36bbe50ed96841d10443bcb670d6554f0a34b761be67ec9c4a8ad2c0c44ca42c";
const ABCD: &str = "88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589";
const E: &str = "3f79bb7b435b05321651daefd374cdc681dc06faa65e374e38337b88ca046dea";
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

// 只解析确定的十六进制常量，摘要不经产品路径反算。
fn digest(text: &str) -> [u8; 32] {
    std::array::from_fn(|index| u8::from_str_radix(&text[index * 2..index * 2 + 2], 16).unwrap())
}

fn stage(bytes: &[u8]) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    // 故意不回绕游标。正式校验应通过固定 FD 的定位读取从零开始。
    Ok(file)
}

fn example_spec() -> DownloadSpec {
    DownloadSpec::new("https://example.test/file", "/tmp/test-target")
}

/// 字节相同也可以有不同的信任结论。本地摘要始终可用于对账。
#[test]
fn whole_digest_is_verified_only_with_external_evidence() -> io::Result<()> {
    let file = stage(b"abcde")?;
    let mut spec = example_spec();
    let expected = digest(ABCDE);
    assert_eq!(verify(&file, &spec, &|| false)?, (expected, Integrity::Unverified));
    spec.sha256 = Some(expected);
    assert_eq!(verify(&file, &spec, &|| false)?, (expected, Integrity::Verified));
    // 相同长度仍不能通过错误的整文件摘要。
    spec.sha256 = Some([0; 32]);
    assert_eq!(verify(&file, &spec, &|| false).unwrap_err().kind(), io::ErrorKind::InvalidData);
    Ok(())
}

/// 末块长度为 1，偏移对齐和块长度独立于摘要检查。
#[test]
fn short_tail_has_to_match_its_own_trusted_digest() -> io::Result<()> {
    let file = stage(b"abcde")?;
    let mut spec = example_spec();
    spec.chunks = Some(ChunkManifest { length: 5, chunk_size: 4, hashes: vec![digest(ABCD), digest(E)] });
    verify_chunk(&spec, 0, b"abcd")?;
    verify_chunk(&spec, 4, b"e")?;
    // 测试同长度内容损坏、错位范围和未到达的尾字节。
    assert!(verify_chunk(&spec, 0, b"abce").is_err());
    assert!(verify_chunk(&spec, 1, b"abcd").is_err());
    assert!(verify_chunk(&spec, 4, b"").is_err());
    assert_eq!(verify(&file, &spec, &|| false)?.1, Integrity::Verified);
    // 同时提供整文件摘要时，块清单通过也不能掩盖整文件错误。
    spec.sha256 = Some([0; 32]);
    assert!(verify(&file, &spec, &|| false).is_err());
    Ok(())
}

/// 长度缺失与声称正确的整文件摘要都不能覆盖错误的块证据。
#[test]
fn incomplete_or_conflicting_file_has_no_publication_digest() -> io::Result<()> {
    let file = stage(b"abcd")?;
    let mut spec = example_spec();
    spec.expected_length = Some(5);
    assert_eq!(verify(&file, &spec, &|| false).unwrap_err().kind(), io::ErrorKind::InvalidData);
    spec.expected_length = Some(4);
    spec.sha256 = Some(digest(ABCD));
    spec.chunks = Some(ChunkManifest { length: 4, chunk_size: 4, hashes: vec![digest(E)] });
    assert!(verify(&file, &spec, &|| false).is_err());
    Ok(())
}

/// 用计数控制中止时机，无须竞态或依赖实际读盘时间。
#[test]
fn interruption_stops_before_consuming_later_buffers() -> io::Result<()> {
    let file = stage(&vec![0; BUFFER * 3])?;
    let seen = Cell::new(0);
    let during_read = || seen.replace(seen.get() + 1) == 1;
    assert_eq!(verify(&file, &example_spec(), &during_read).unwrap_err().kind(), io::ErrorKind::Interrupted);
    assert_eq!(seen.into_inner(), 2);
    Ok(())
}

#[test]
fn empty_file_can_be_verified_and_cancelled() -> io::Result<()> {
    let file = stage(b"")?;
    // 零长度清单没有实际分块，但仍是调用方约束的空文件。
    let spec = DownloadSpec {
        sha256: Some(digest(EMPTY)),
        chunks: Some(ChunkManifest { length: 0, chunk_size: 4, hashes: vec![] }),
        ..example_spec()
    };
    // 空文件也走一次取消检查，成功须满足提供的两种证据。
    assert_eq!(verify(&file, &spec, &|| false)?.1, Integrity::Verified);
    assert_eq!(verify(&file, &spec, &|| true).unwrap_err().kind(), io::ErrorKind::Interrupted);
    Ok(())
}
