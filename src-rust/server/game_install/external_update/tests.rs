//! 真实 inode、同卷移动和隔离槽只在临时目录内构造，不读取当前用户数据。

use super::{slots::Slots, *};
use crate::{
    checksum::hex,
    server::game_install::manifest::{Asset, ChunkBlock, ChunkFile, Hash},
};
use rustix::fs::{RenameFlags, renameat_with};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const TOKEN: &str = "cafedead000000000000000000000000";

// 每个夹具只声明实际要匹配的内容，来源地址不在只读扫描或发布中使用。
fn asset(path: &str, contents: &[u8]) -> Asset {
    Asset {
        path: path.to_owned(),
        size: contents.len() as u64,
        urls: vec!["https://example.invalid/data".to_owned()],
        hash: Hash::Sha256(hex(Sha256::digest(contents))),
    }
}

// 保留真实计划形状以区分压缩资产序号和正文序号。
fn plan(assets: Vec<Asset>) -> Plan {
    Plan {
        game_id: "fixture".to_owned(),
        folder: "Game".to_owned(),
        revision: "0".repeat(64),
        required_launcher: None,
        prefix_launcher: None,
        channel: "official".to_owned(),
        quality: "full".to_owned(),
        version: "2".to_owned(),
        entry: assets[0].path.clone(),
        total_size: assets.iter().map(|asset| asset.size).sum(),
        assets,
        install: Install::Files {},
        target_sha256: "1".repeat(64),
    }
}

fn staged(bytes: &[u8]) -> io::Result<File> {
    // 故意保留文件游标在末尾，发布必须读整个固定句柄。
    let mut file = tempfile::tempfile()?;
    file.write_all(bytes)?;
    Ok(file)
}

// 直接固定临时根而不是走当前 HOME，任一用例都能独立运行。
fn temp_root() -> io::Result<(tempfile::TempDir, File)> {
    let tree = tempfile::tempdir()?;
    let root = File::open(tree.path())?;
    Ok((tree, root))
}

fn source(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|error| at(&path.display().to_string(), error))
}

fn expect_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    // 回归失败时保留是当前名、竞争文件还是私有槽中的旧件。
    let actual = fs::read(path)?;
    assert_eq!(actual, bytes, "{}", path.display());
    Ok(())
}

fn move_fixture(from: &Path, to: &Path) -> io::Result<()> {
    let moved = fs::rename(from, to);
    moved.map_err(|error| at(&format!("{} → {}", from.display(), to.display()), error))
}

// 共用真实根和旧文件，不把每条检查伪装成不同的文件系统部署。
fn old_game() -> io::Result<(tempfile::TempDir, File, PathBuf, Plan)> {
    let (tree, root) = temp_root()?;
    let target = tree.path().join("game.exe");
    source(&target, b"old")?;
    Ok((tree, root, target, plan(vec![asset("game.exe", b"new")])))
}

#[test]
fn updates_only_changed_files_and_verifies_unchanged_files() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    let game = tree.path().join("game.exe");
    let unchanged = tree.path().join("body.dat");
    let save = tree.path().join("save.dat");
    source(&game, b"old")?;
    fs::set_permissions(&game, fs::Permissions::from_mode(0o755))?;
    // 清单外的存档同时存在，不能因更新被当作多余正文清理。
    source(&unchanged, b"body")?;
    source(&save, b"keep")?;
    let plan = plan(vec![asset("nested/dir/empty", b""), asset("body.dat", b"body"), asset("game.exe", b"new")]);
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    // 分页与媒体均保留各自的冻结顺序；空文件仍要发布但不增加字节数。
    assert_eq!(delta.assets, [0, 2]);
    assert_eq!(delta.download_bytes, 3);
    assert!(!delta.changes[0].is_replacement());
    assert!(delta.changes[1].is_replacement());
    // 新增和替换走同一个发布入口，随后整体校验不得改变未列出的存档。
    for (change, bytes) in delta.changes.iter().zip([b"".as_slice(), b"new"]) {
        publish((&root, TOKEN), &plan, (change, &staged(bytes)?))?;
    }
    verify(&root, &plan, &mut |_, _, _, _, _| {})?;
    // 结算也不授权清理根下其他数据。
    finish((&root, TOKEN))?;
    expect_bytes(&save, b"keep")?;
    assert_eq!(fs::metadata(&game)?.mode() & 0o777, 0o755);
    // 写入等长数据，确保最终校验不会只核对发布清单或长度。
    source(&unchanged, b"edit")?;
    assert!(verify(&root, &plan, &mut |_, _, _, _, _| {}).is_err());
    Ok(())
}

// 块序号故意复用，测试不依赖网络传输或压缩格式的实现细节。
fn block_file(path: &str, bytes: &[u8], blocks: &[usize]) -> ChunkFile {
    ChunkFile {
        path: path.to_owned(),
        size: bytes.len() as u64,
        md5: hex(md5::Md5::digest(bytes)),
        blocks: blocks.iter().map(|&asset| ChunkBlock { asset, bytes: 1 }).collect(),
    }
}

#[test]
fn deduplicates_sophon_media_and_handles_empty_outputs() -> io::Result<()> {
    let (tree, root) = temp_root()?;
    // 非变更文件引用的块不能计入传输，即使同包其他输出缺失。
    source(&tree.path().join("steady"), b"Y")?;
    let mut plan = plan(vec![asset("compressed", b"one"), asset("other-block", b"unused")]);
    plan.install = Install::Blocks {
        files: vec![
            block_file("b", b"X", &[0]),
            block_file("steady", b"Y", &[1]),
            block_file("a", b"XX", &[0, 0]),
            block_file("empty", b"", &[]),
        ],
        unpacked_bytes: 4,
    };
    // 分页索引是最终文件的序号，与唯一下载对象的序号独立。
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    assert_eq!(delta.assets, [0]);
    assert_eq!(delta.download_bytes, 3);
    assert_eq!(
        delta.changes.iter().map(|change| (change.path.as_str(), change.index)).collect::<Vec<_>>(),
        [("b", 0), ("a", 2), ("empty", 3)]
    );
    Ok(())
}

#[test]
// 先测试原 inode 上的写入，然后测试摘要相同但 inode 已换入的情况。
fn preserves_a_concurrent_same_length_edit_and_same_bytes_swap() -> io::Result<()> {
    let (tree, root, target, plan) = old_game()?;
    let new = staged(b"new")?;
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    source(&target, b"abc")?;
    assert!(publish((&root, TOKEN), &plan, (&delta.changes[0], &new)).is_err());
    expect_bytes(&target, b"abc")?;
    let delta = scan(&root, &plan, &mut |_, _, _, _, _| {})?;
    let swapped = tree.path().join("same-contents.exe");
    // 相同旧摘要也不代表可以覆盖不同 inode。
    source(&swapped, b"abc")?;
    move_fixture(&swapped, &target)?;
    assert!(publish((&root, TOKEN), &plan, (&delta.changes[0], &new)).is_err());
    expect_bytes(&target, b"abc")?;
    Ok(())
}

mod progress;
mod recovery;
mod unsafe_paths;
