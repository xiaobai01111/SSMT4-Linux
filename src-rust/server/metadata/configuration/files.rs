//! 配置与资源恢复必须先固定普通文件；链接、设备和管道不是可覆盖的原件。

use super::invalid;
use crate::server::filesystem::{descriptor, write_new_at};
use rustix::fs::{Mode, OFlags, openat};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Permissions, TryLockError},
    io,
    os::unix::fs::{MetadataExt, PermissionsExt},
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
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pinned = match openat(parent, name, flags, Mode::empty()) {
        Ok(file) => File::from(file),
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    if !pinned.metadata()?.is_file() {
        return Err(invalid());
    }
    let reader = File::open(descriptor(&pinned))?;
    Ok(Some(reader))
}

// 原字节可能含凭据：只在活动卷的私有目录中保全，绝不复制到 Metadata。
// 原件文件和私有目录同步完成后，调用方才可改名或删除活动名称。
pub(in crate::server) fn preserve(parent: &File, name: &OsStr) -> io::Result<()> {
    let Some(mut source) = raw_file(parent, name)? else { return Ok(()) };
    let archive =
        tempfile::Builder::new().prefix(".ssmt4-recovery-").permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(parent))?;
    let directory = File::open(archive.path())?;
    write_new_at(&directory, name, |output| io::copy(&mut source, output).map(drop))?;
    drop(archive.keep());
    parent.sync_all()
}
