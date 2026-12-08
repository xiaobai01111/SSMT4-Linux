//! 配置与资源恢复必须先固定普通文件；链接、设备和管道不是可覆盖的原件。

use super::invalid;
use crate::server::filesystem::descriptor;
use rustix::fs::{Mode, OFlags, openat};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, TryLockError},
    io,
    os::unix::fs::MetadataExt,
};

// 活动写者先锁业务目录。扫描不等待持锁写者，避免与恢复库存储形成逆序。
pub(in crate::server) fn try_read_lock(root: &File) -> io::Result<()> {
    match root.try_lock_shared() {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => Err(io::Error::new(io::ErrorKind::WouldBlock, "Another session is writing this metadata")),
        Err(TryLockError::Error(error)) => Err(error),
    }
}

// 见证包含文件身份；同名新 inode 不能冒充报告中确认保留的原件。
pub(in crate::server) fn file_witness(parent: &File, name: &OsStr) -> io::Result<Option<String>> {
    let Some(mut file) = raw_file(parent, name)? else { return Ok(None) };
    let meta = file.metadata()?;
    let mut hash = Sha256::new();
    hash.update(meta.dev().to_le_bytes());
    hash.update(meta.ino().to_le_bytes());
    hash.update(meta.mode().to_le_bytes());
    // 身份字段与原件字节使用同一流式摘要，无需分配整份原件。
    crate::checksum::update(&mut file, &mut hash)?;
    Ok(Some(crate::checksum::hex(hash.finalize())))
}

// 先以 O_PATH 固定目录项，才能在不打开设备或管道的前提下核对文件类型。
pub(in crate::server) fn raw_file(parent: &File, name: &OsStr) -> io::Result<Option<File>> {
    let Some(pinned) = pin_file(parent, name)? else { return Ok(None) };
    let file = File::open(descriptor(&pinned))?;
    Ok(Some(file))
}

pub(super) fn pin_file(parent: &File, name: &OsStr) -> io::Result<Option<File>> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pinned = match openat(parent, name, flags, Mode::empty()) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !pinned.metadata()?.is_file() {
        return Err(invalid());
    }
    Ok(Some(pinned))
}
