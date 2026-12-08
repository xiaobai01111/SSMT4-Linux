//! 读取原件时固定 inode，发布则固定同卷父目录；原件副本只留在私有目录。

use super::super::{Disk, GAME, Item, ReadOnly, configuration, game, invalid, optional};
use crate::server::filesystem::{FileMark, mount_id, write_new_at};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Write},
    os::unix::fs::MetadataExt,
};

// 记录设备号、inode 和模式；相同内容的同名新文件不能当作前态删除。
#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Original {
    device: u64,
    inode: u64,
    mode: u32,
    pub hash: String,
}

impl Original {
    fn from_file(file: &File, hash: String) -> io::Result<Self> {
        let info = file.metadata()?;
        Ok(Self { device: info.dev(), inode: info.ino(), mode: info.mode(), hash })
    }

    pub(super) fn capture(file: &File) -> io::Result<Self> {
        Self::from_file(file, file_hash(file)?)
    }
}

pub(super) fn file_hash(mut file: &File) -> io::Result<String> {
    let mut hash = Sha256::new();
    crate::checksum::update(&mut file, &mut hash)?;
    Ok(crate::checksum::hex(hash.finalize()))
}

// 游戏包与清单树各自验证相对路径，再核对父目录没有跨入绑定挂载。
fn parent<'a>(root: &File, item: &Item, (path, create): (&'a str, bool)) -> io::Result<(File, &'a OsStr)> {
    let (target, name) = open_parent(root, item, (path, create))?;
    check_mount(root, &target)?;
    Ok((target, name))
}

fn open_parent<'a>(root: &File, item: &Item, (path, create): (&'a str, bool)) -> io::Result<(File, &'a OsStr)> {
    if item.kind == GAME { game::parent(root, path, create) } else { Disk::parent_at(root, path, create) }
}

fn check_mount(root: &File, target: &File) -> io::Result<()> {
    if mount_id(target)? != mount_id(root)? {
        return Err(io::Error::other("Resource metadata crosses a volume boundary"));
    }
    Ok(())
}

pub(super) fn check_destination(root: &File, item: &Item, path: &str) -> io::Result<()> {
    // 白名单的父路径至多一层；缺失时直接使用调用方已检查的根。
    if let Some((target, _)) = optional(open_parent(root, item, (path, false)))? {
        ReadOnly::Target.check(&target)?;
        check_mount(root, &target)?;
    }
    Ok(())
}

pub(super) fn live(root: &File, item: &Item, path: &str) -> io::Result<Option<File>> {
    // 只有路径不存在才视为缺失；其他打开失败不得当成可覆盖的空位置。
    let Some((parent, name)) = optional(parent(root, item, (path, false)))? else {
        return Ok(None);
    };
    configuration::raw_file(&parent, name)
}

// 目录内使用日志序号，不拿接受恢复的业务路径当作备份文件名。
fn staged_name(prefix: &str, index: usize) -> String {
    format!("{prefix}-{index}")
}

pub(super) fn staged(directory: &File, prefix: &str, index: usize) -> io::Result<Option<File>> {
    configuration::raw_file(directory, OsStr::new(&staged_name(prefix, index)))
}

// 原件可能因损坏而无法解析，或含明文凭据；只保全活动卷上的私有字节副本。
pub(super) fn backup(root: (&File, &Item), path: &str, (directory, index): (&File, usize)) -> io::Result<Option<Original>> {
    let Some(mut file) = live(root.0, root.1, path)? else { return Ok(None) };
    let name = staged_name("before", index);
    write_new_at(directory, OsStr::new(&name), |out| io::copy(&mut file, out).map(drop))?;
    // 摘要来自回读副本；若备份过程中活动原件变化，核对前态时会拒绝发布。
    let saved = configuration::raw_file(directory, OsStr::new(&name))?.ok_or_else(invalid)?;
    Original::from_file(&file, file_hash(&saved)?).map(Some)
}

// 归档副本始终留在私有目录；另一个独占 inode 才会改名为公开文件。
pub(super) fn stage(directory: &File, index: usize, bytes: &[u8]) -> io::Result<(String, FileMark)> {
    for prefix in ["after", "publish"] {
        let name = staged_name(prefix, index);
        write_new_at(directory, OsStr::new(&name), |out| out.write_all(bytes))?;
    }
    let source = staged(directory, "publish", index)?.ok_or_else(invalid)?;
    let mark = FileMark::capture(&source)?;
    if !mark.ordinary_leaf() {
        return Err(invalid());
    }
    Ok((crate::checksum::hex(Sha256::digest(bytes)), mark))
}

// 核对后态用的文件句柄与私有副本分别打开；补同步不再通过公开名重开正文。
pub(super) fn sync_published((root, directory): (&File, &File), (item, path): (&Item, &str), file: Option<File>) -> io::Result<()> {
    if let Some(file) = file {
        file.sync_all()?;
    }
    let (parent, _) = parent(root, item, (path, false))?;
    directory.sync_all()?;
    parent.sync_all()?;
    root.sync_all()
}

pub(super) fn publish((root, directory): (&File, &File), item: &Item, (index, swap): (usize, &super::journal::Swap)) -> io::Result<()> {
    let (parent, target) = parent(root, item, (&swap.path, swap.after.is_some()))?;
    if swap.after.is_some() {
        let flags = if swap.before.is_none() { RenameFlags::NOREPLACE } else { RenameFlags::empty() };
        renameat_with(directory, staged_name("publish", index), &parent, target, flags)?;
    } else {
        // 缺失不足以证明本批执行过删除；原 inode 移入私有槽，独立原件副本仍保留。
        renameat_with(&parent, target, directory, staged_name("removed", index), RenameFlags::NOREPLACE)?;
    }
    Ok(())
}
