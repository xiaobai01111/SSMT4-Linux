//! 所有反例只写临时目录；每次都核对外部哨兵未变，避免把「返回错误但仍写出目标」当作成功。

use super::{ArchiveFormat, Source, Spec, command, contents, extract, store, unpack, volume};
use std::{
    fs::{self, File},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};
use tempfile::tempdir;

// 直接写 tar 头，避免高层归档器把特殊条目和危险路径自动规范化。
const MAKE_TAR: &str = r#"
import tarfile,io,sys
with tarfile.open('media.tar','w',format=tarfile.PAX_FORMAT) as tar:
    for item in sys.argv[1:]:
        typ,name=item.split(':',1)
        h=tarfile.TarInfo(name)
        if typ=='f': h.size=1; tar.addfile(h,io.BytesIO(b'x')); continue
        h.type={'d':tarfile.DIRTYPE,'s':tarfile.SYMTYPE,'h':tarfile.LNKTYPE,'p':tarfile.FIFOTYPE,'c':tarfile.CHRTYPE}[typ]
        if typ in ('s','h'): h.linkname='../sentinel'
        tar.addfile(h)
"#;

fn tar(dir: &Path, items: &[&str]) {
    // 保留向量元素中的路径原始拼写，不通过 shell 或文件系统生成成员名。
    let args: Vec<_> = ["-c", MAKE_TAR].into_iter().chain(items.iter().copied()).collect();
    command(dir, "python3", &args);
}

#[test]
fn reject_nonportable_paths_special_files_and_collisions() {
    let home = tempdir().unwrap();
    let dir = home.path();
    store(dir.join("sentinel"), b"unchanged");
    let sets: &[&[&str]] = &[
        // Unicode 的分解形式与大小写冲突在 Windows 目录中尤其容易被误写。
        &["f:../sentinel"],
        &["f:/absolute"],
        &["f:C:/outside"],
        &["f:a\\b"],
        &["f:a/./x"],
        &["f:a//b"],
        &["f:NUL.bin"],
        &["f:trailing."],
        &["s:link"],
        &["h:hard"],
        &["c:dev"],
        &["p:fifo"],
        &["f:x", "f:x"],
        &["f:Same", "f:same"],
        &["f:é", "f:e\u{301}"],
        &["f:a", "f:a/nested"],
        &["f:a/nested", "f:a"],
        &["f:Dir/a", "f:dir/b"],
        &["d:a", "d:a"],
    ];
    for set in sets {
        // 每组独立生成结构完整的 tar，失败原因来自条目和路径策略。
        reject_tar_entries(dir, set);
    }
}

fn reject_tar_entries(dir: &Path, entries: &[&str]) {
    tar(dir, entries);
    // 把输出目录设在哨兵旁边，使上级路径确实会触及这份夹具。
    let out = tempfile::tempdir_in(dir).unwrap();
    let root = File::open(out.path()).expect("打开归档输出夹具");
    // 使用实际展开量，避免测试误因预算过小或过大失败。
    let size = entries.iter().filter(|item| item.starts_with("f:")).count() as u64;
    let result =
        extract(&[volume(&dir.join("media.tar"))], &root, (Spec { root: ".", format: &ArchiveFormat::Tar, unpacked_bytes: size }, &|_| {}));
    assert!(result.is_err(), "accepted {entries:?}");
    assert_eq!(contents(dir.join("sentinel")), b"unchanged");
}

#[test]
fn reject_wrong_roots_wrong_formats_or_existing_targets() {
    let home = tempdir().unwrap();
    let dir = home.path();
    tar(dir, &["f:wrapper/game", "f:outside"]);
    let parts = [volume(&dir.join("media.tar"))];
    // 固定介质单独改变外部选项，证明安装计划必须与正文匹配。
    assert!(unpack(&parts, &ArchiveFormat::Tar, ("wrapper", 2)).is_err());
    assert!(unpack(&parts, &ArchiveFormat::Zip, (".", 2)).is_err());
    // 同时检查提前拒绝小预算和 EOF 时识别多报预算。
    for declared in [0, 1, 3, u64::MAX] {
        assert!(unpack(&parts, &ArchiveFormat::Tar, (".", declared)).is_err());
    }
    let out = tempdir().unwrap();
    store(dir.join("sentinel"), b"outside");
    // 刻意占用即将写入的叶名；外部普通文件不能被归档覆盖。
    symlink(dir.join("sentinel"), out.path().join("outside")).unwrap();
    let target = File::open(out.path()).unwrap();
    assert!(extract(&parts, &target, (Spec { root: ".", format: &ArchiveFormat::Tar, unpacked_bytes: 2 }, &|_| {})).is_err());
    assert_eq!(contents(dir.join("sentinel")), b"outside");
}

fn failing_zip(path: &Path, data: &[u8]) {
    // 先替换测试文件再打开新卷，避免操作正在读取的卷。
    store(path, data);
    assert!(unpack(&[volume(path)], &ArchiveFormat::Zip, ("Bundle", 19000)).is_err());
}

fn stored_zip(source: &Source, name: &str) -> PathBuf {
    let dir = source.dir.path();
    // 未压缩的 ZIP 可分别改动头部和正文，不需要配合编解码器重算载荷。
    command(dir, "7z", &["a", "-tzip", "-mx=0", name, "Bundle"]);
    dir.join(name)
}

#[test]
fn reject_spanned_encrypted_unknown_method_and_truncated_zip() {
    let source = Source::new();
    let dir = source.dir.path();
    let data = contents(stored_zip(&source, "plain.zip"));
    // 从文件尾定位实际结束记录，避免把正文内的同字节串当成结构签名。
    let record = data.windows(4).rposition(|s| s == b"PK\x05\x06").unwrap();
    let central = u32::from_le_bytes(data[record + 16..record + 20].try_into().unwrap()) as usize;
    let path = dir.join("invalid.zip");
    // EOCD 中非零本盘号表示原生磁盘，而不是可拼接的普通分片。
    let mut spanned = data.clone();
    spanned[record + 4] = 1;
    // 高位压缩方法不能被窄化成合法的低八位方法。
    let mut unknown_method = data.clone();
    unknown_method[central + 11] = 1;
    // 每份副本只改一个约束，结束记录缺失也独立验证。
    for invalid in [&spanned[..], &data[..record], &unknown_method[..]] {
        failing_zip(&path, invalid);
    }
    // 用工具产生实际加密 ZIP，覆盖不仅修改首部标识的情形。
    command(dir, "7z", &["a", "-tzip", "-psecret", "encrypted.zip", "Bundle"]);
    assert!(unpack(&[volume(&dir.join("encrypted.zip"))], &ArchiveFormat::Zip, ("Bundle", 19000)).is_err());
}

#[test]
fn reject_payload_crc_and_declared_volume_length_mismatch() {
    let source = Source::new();
    let path = stored_zip(&source, "data.zip");
    let mut zip = contents(&path);
    // store 方法不变换正文；只翻转数据区一位，其余目录及元数据完全保留。
    let index = zip.windows(16).position(|w| w == &source.body[..16]).unwrap();
    zip[index] ^= 0x10;
    let corrupt = source.dir.path().join("corrupt.zip");
    failing_zip(&corrupt, &zip);
    // 每卷基于已固定 FD 检查实际大小，而不是接受调用方的总长度。
    let mut wrong = volume(&path);
    wrong.length += 1;
    let error = unpack(&[wrong], &ArchiveFormat::Zip, ("Bundle", 19000)).unwrap_err();
    // 同时核对诊断指出错误卷，而不是把失败归到文件 CRC 路径。
    assert!(error.to_string().contains("data.zip") && error.to_string().contains("长度"), "{error}");
}

#[test]
fn reject_truncated_tar_and_invalid_compression_footer() {
    let source = Source::new();
    let dir = source.dir.path();
    command(dir, "tar", &["-cf", "input.tar", "Bundle"]);
    let plain = fs::read(dir.join("input.tar")).unwrap();
    // 纯 tar 在正文中截断，对照下方只破坏压缩层尾部的反例。
    store(dir.join("broken"), &plain[..plain.len() / 2]);
    assert!(unpack(&[volume(&dir.join("broken"))], &ArchiveFormat::Tar, ("Bundle", 19000)).is_err());
    // tar 目录已到 EOF 也必须消费压缩器尾部，检查 gzip CRC 或 xz/zstd 的完整结束帧。
    for codec in ["gzip", "xz", "zstd"] {
        let mut bytes = command(dir, codec, &["-c", "input.tar"]);
        if codec == "gzip" {
            let footer = bytes.len() - 8;
            bytes[footer] ^= 1;
        } else {
            bytes.truncate(bytes.len() - 3);
        }
        store(dir.join("broken"), bytes);
        assert!(unpack(&[volume(&dir.join("broken"))], &ArchiveFormat::Tar, ("Bundle", 19000)).is_err(), "{codec}");
    }
}

#[test]
fn reject_zip64_directory_count_before_allocating_entries() {
    let home = tempdir().unwrap();
    // 只构造真实 ZIP64 结束记录，不生成百万个垃圾条目。目录几何上起止均为零。
    let mut end = [0u8; 56];
    end[..4].copy_from_slice(b"PK\x06\x06");
    end[4..12].copy_from_slice(&44u64.to_le_bytes());
    end[24..32].copy_from_slice(&1_000_001u64.to_le_bytes());
    end[32..40].copy_from_slice(&1_000_001u64.to_le_bytes());
    let mut locator = [0u8; 20];
    locator[..4].copy_from_slice(b"PK\x06\x07");
    locator[16] = 1;
    // 保持单磁盘和合法定位器；旧头中的满值计数只能由 ZIP64 补充。
    let mut classic = [0u8; 22];
    classic[..4].copy_from_slice(b"PK\x05\x06");
    classic[8..12].fill(0xff);
    let path = home.path().join("count.zip");
    store(&path, [end.as_slice(), &locator, &classic].concat());
    let error = unpack(&[volume(&path)], &ArchiveFormat::Zip, (".", 0)).unwrap_err();
    // 命中条目预算，而不是因缺少第一个中央头才报错。
    assert!(error.to_string().contains("条目计数异常"), "{error}");
}
