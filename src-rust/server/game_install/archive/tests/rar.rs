//! 固定 libarchive v3.8.1 的原生八卷 RAR5，测试不依赖未提交的 rar 工具或网络。

use super::{ArchiveFormat, command, contents, sorted_volumes, unpack};
use flate2::Crc;
use std::{fs, os::unix::fs::FileExt, path::Path};
use tempfile::tempdir;

// 两个正文尺寸来自夹具本身，不使用本机解码输出作为预期值。
const TOTAL: u64 = 144608 + 365672;
const DECODE: &str = r#"
import binascii, pathlib, sys
for item in pathlib.Path(sys.argv[1]).glob('*.rar.uu'):
    lines = item.read_bytes().splitlines()
    assert lines[-1] == b'end' and lines[0].startswith(b'begin 644 ')
    pathlib.Path(item.stem).write_bytes(b''.join(map(binascii.a2b_uu, lines[1:-1])))
"#;

// 上游 uu 只作为不透明介质解码；产物内容通过上游两个独立固定 CRC 核对。
fn materialize(dir: &Path) {
    let fixtures = concat!(env!("CARGO_MANIFEST_DIR"), "/src-rust/tests/game_install_archive/fixtures");
    command(dir, "python3", &["-c", DECODE, fixtures]);
}

#[test]
fn native_eight_volume_outputs_match_upstream() {
    let media = tempdir().unwrap();
    materialize(media.path());
    let parts = sorted_volumes(media.path(), "test_read");
    assert_eq!(parts.len(), 8);
    // 使用“.” 保留原路径，也覆盖无显式目录表时的祖先目录创建。
    let out = unpack(&parts, &ArchiveFormat::Rar5, (".", TOTAL)).unwrap();
    let bin = out.path().join("home/antek/temp/build/unrar5/libarchive/bin");
    assert_eq!(fs::read_dir(&bin).unwrap().count(), 2);
    for (name, expected) in [("bsdcat_test", 0x35277473), ("bsdtar_test", 0xe59665f8)] {
        let mut crc = Crc::new();
        crc.update(&contents(bin.join(name)));
        assert_eq!(crc.sum(), expected, "{name}");
    }
}

#[test]
fn native_missing_middle_tail_and_wrong_order_name_the_volume() {
    let media = tempdir().unwrap();
    materialize(media.path());
    let mut parts = sorted_volumes(media.path(), "test_read");
    let tail = parts.pop().unwrap();
    // 即使最后一项文件数据碰巧在前卷结束，有后续标志的卷也不能作为尾卷。
    let missing = unpack(&parts, &ArchiveFormat::Rar5, (".", TOTAL)).unwrap_err();
    assert!(missing.to_string().contains("part07.rar"), "{missing}");
    parts.push(tail);
    parts.swap(1, 2);
    let swapped = unpack(&parts, &ArchiveFormat::Rar5, (".", TOTAL)).unwrap_err();
    assert!(swapped.to_string().contains("part03.rar"), "{swapped}");
    let skipped = parts.remove(2);
    assert!(skipped.name.contains("part02.rar"));
    let gap = unpack(&parts, &ArchiveFormat::Rar5, (".", TOTAL)).unwrap_err();
    assert!(gap.to_string().contains("part03.rar"), "{gap}");
}

// 坏数据测试与卷结构测试独立，确保即使顺序和长度相符也不能放行。
#[test]
fn corrupted_native_payload_fails_crc_or_decode() {
    let media = tempdir().unwrap();
    materialize(media.path());
    let parts = sorted_volumes(media.path(), "test_read");
    let mut byte = [0];
    // 改动已固定 inode 中的压缩数据，不只检验卷名或长度。
    let path = media.path().join(&parts[4].name);
    let editable = fs::File::options().read(true).write(true).open(path);
    let corrupt = editable.expect("打开同一 RAR5 分卷以破坏正文");
    corrupt.read_exact_at(&mut byte, 1024).unwrap();
    corrupt.write_all_at(&[byte[0] ^ 0xff], 1024).unwrap();
    assert!(unpack(&parts, &ArchiveFormat::Rar5, (".", TOTAL)).is_err());
}
