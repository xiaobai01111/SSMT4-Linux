//! 读取原件时固定 inode，发布则固定同卷父目录；原件副本只留在私有目录。

use super::super::{Disk, GAME, Item, configuration, game, invalid, optional};
use crate::server::filesystem::{mount_id, write_at, write_new_at};
use rustix::fs::{AtFlags, unlinkat};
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
}

pub(super) fn file_hash(file: &mut File) -> io::Result<String> {
    let mut hash = Sha256::new();
    crate::checksum::update(file, &mut hash)?;
    Ok(crate::checksum::hex(hash.finalize()))
}

// 游戏包与清单树各自验证相对路径，再核对父目录没有跨入绑定挂载。
fn parent<'a>(root: &File, item: &Item, (path, create): (&'a str, bool)) -> io::Result<(File, &'a OsStr)> {
    let (target, name) = if item.kind == GAME { game::parent(root, path, create)? } else { Disk::parent_at(root, path, create)? };
    if mount_id(&target)? != mount_id(root)? {
        return Err(io::Error::other("Resource metadata crosses a volume boundary"));
    }
    Ok((target, name))
}

fn original_file(root: &File, item: &Item, path: &str) -> io::Result<Option<File>> {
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

pub(super) fn read_original(root: &File, item: &Item, path: &str) -> io::Result<Option<Original>> {
    let Some(mut file) = original_file(root, item, path)? else { return Ok(None) };
    let hash = file_hash(&mut file)?;
    Original::from_file(&file, hash).map(Some)
}

// 原件可能因损坏而无法解析，或含明文凭据；只保全活动卷上的私有字节副本。
pub(super) fn backup(root: (&File, &Item), path: &str, (directory, index): (&File, usize)) -> io::Result<Option<Original>> {
    let Some(mut file) = original_file(root.0, root.1, path)? else { return Ok(None) };
    let name = staged_name("before", index);
    write_new_at(directory, OsStr::new(&name), |out| io::copy(&mut file, out).map(drop))?;
    // 摘要来自回读副本；若备份过程中活动原件变化，核对前态时会拒绝发布。
    let mut saved = configuration::raw_file(directory, OsStr::new(&name))?.ok_or_else(invalid)?;
    Original::from_file(&file, file_hash(&mut saved)?).map(Some)
}

// 后态来源已按业务规则生成；完整写入暂存文件后才记录它的摘要。
pub(super) fn stage(directory: &File, index: usize, bytes: &[u8]) -> io::Result<String> {
    let name = staged_name("after", index);
    write_new_at(directory, OsStr::new(&name), |out| out.write_all(bytes))?;
    Ok(crate::checksum::hex(Sha256::digest(bytes)))
}

// 对已经发布的后态补做持久化，处理进程死在 rename 或 unlink 与同步之间的情况。
pub(super) fn sync_published(root: &File, item: &Item, path: &str) -> io::Result<()> {
    let (parent, name) = parent(root, item, (path, false))?;
    if let Some(file) = configuration::raw_file(&parent, name)? {
        file.sync_all()?;
    }
    // 同步父目录与批次根，补上掉电前可能尚未持久化的目录项变动。
    parent.sync_all()?;
    root.sync_all()
}

// 仅新增或替换时创建父目录；删除不能借恢复流程制造不存在的目录。
pub(super) fn publish(root: &File, item: &Item, (path, source): (&str, Option<File>)) -> io::Result<()> {
    let (parent, target) = parent(root, item, (path, source.is_some()))?;
    if let Some(mut file) = source {
        write_at(&parent, target, |out| io::copy(&mut file, out).map(drop))?;
    } else {
        unlinkat(&parent, target, AtFlags::empty())?;
        parent.sync_all()?;
    }
    root.sync_all()
}
