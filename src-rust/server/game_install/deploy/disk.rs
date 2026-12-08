//! 固定父目录、单分量名称和 inode 共同授权改名；
//! 字符串路径只用于展示与空间查询。

use super::conflict;
use crate::server::{
    download::object_identity,
    filesystem::{descriptor, storage_volume},
    task_cache,
};
use rustix::fs::{Mode, OFlags, RenameFlags, ResolveFlags, openat2, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};

pub(in crate::server::game_install) type Id = [u8; 16];
pub(in crate::server::game_install) type Name<'a> = (&'a File, &'a str);
pub(super) const STAGE: &str = ".game-stage-";

pub(super) fn checked(at: Name<'_>, expected: Id) -> io::Result<File> {
    let dir = task_cache::local_child(at.0, at.1.as_ref())?;
    if !storage_volume::matches_packed(&dir, expected)? {
        return Err(conflict(at.1));
    }
    Ok(dir)
}

pub(super) fn checked_live(at: Name<'_>, held: &File) -> io::Result<File> {
    let dir = task_cache::local_child(at.0, at.1.as_ref())?;
    if object_identity(&dir)? != object_identity(held)? {
        return Err(conflict(at.1));
    }
    Ok(dir)
}

// 随机名仅来自本目录暂存器；
// 即使磁盘日志被拷贝，也不接受路径或其他暂存类型。
pub(in crate::server::game_install) fn staged_name(prefix: &str, name: &str) -> io::Result<()> {
    let token = name.strip_prefix(prefix).ok_or_else(|| conflict(name))?;
    if token.len() != 16 || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
        return Err(conflict(name));
    }
    Ok(())
}

pub(super) fn optional(dir: io::Result<File>) -> io::Result<Option<File>> {
    match dir {
        Ok(dir) => Ok(Some(dir)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

// 只要源名仍存在，两端就不能同时占用；
// 不能因路径或收据长得相似而接管外来目录。
pub(in crate::server::game_install) fn relocate(src: Name<'_>, dst: Name<'_>, expected: Id) -> io::Result<File> {
    let result = if let Some(held) = optional(checked(src, expected))? {
        renameat_with(src.0, src.1, dst.0, dst.1, RenameFlags::NOREPLACE)
            .map_err(|e| io::Error::new(io::Error::from(e).kind(), format!("独占发布 {}：{e}", dst.1)))?;
        // held 活到二次验证之后，即使名称被换绑也不会因 inode 回收而错误匹配。
        checked_live(dst, &held)?
    } else {
        checked(dst, expected)?
    };
    // 崩溃可能发生在 rename 后、任一父目录 fsync 前，重放也要做两次同步。
    src.0.sync_all()?;
    if !std::ptr::eq(src.0, dst.0) {
        dst.0.sync_all()?;
    }
    Ok(result)
}

#[derive(Serialize, Deserialize)]
pub(super) struct Slot {
    pub initial: String,
    pub inode: Id,
}

impl Slot {
    pub fn stage(parent: &File) -> io::Result<(Self, File)> {
        // 未写入日志就崩溃最多留下未认领的随机名，绝不覆盖或清理它。
        let path = tempfile::Builder::new().prefix(STAGE).rand_bytes(16).tempdir_in(descriptor(parent))?.keep();
        let name = path.file_name().and_then(OsStr::to_str).ok_or_else(|| conflict("暂存名"))?;
        let dir = task_cache::local_child(parent, name.as_ref())?;
        let slot = Self { initial: name.to_owned(), inode: object_identity(&dir)? };
        parent.sync_all()?;
        Ok((slot, dir))
    }

    pub fn place(&self, parent: &File, name: &str) -> io::Result<File> {
        staged_name(STAGE, &self.initial)?;
        relocate((parent, &self.initial), (parent, name), self.inode)
    }
}

// O_PATH 不打开设备/FIFO；
// 只取同一挂载上的独立普通文件，然后从固定 FD 重新打开。
pub(in crate::server::game_install) fn regular(root: &File, path: &Path) -> io::Result<File> {
    let flags = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    let fd = File::from(openat2(root, path, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), flags)?);
    let m = fd.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other(format!("不是独立普通文件：{}", path.display())));
    }
    let result = File::open(descriptor(&fd));
    result.map_err(|e| io::Error::new(e.kind(), format!("打开普通文件 {}：{e}", path.display())))
}

pub(super) fn empty(dir: &File) -> io::Result<()> {
    if fs::read_dir(descriptor(dir))?.next().transpose()?.is_some() {
        return Err(conflict("应为空的保留目录"));
    }
    Ok(())
}
