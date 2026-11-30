//! 文件锁只协调下载服务，Config 仍独立管理自己的目录锁。

use super::super::filesystem::{UserDirs, descriptor};
use rustix::fs::{FlockOperation, Mode, OFlags, flock, openat};
use rustix::io::Errno;
use std::{fs::File, io, os::unix::fs::MetadataExt};

pub(super) struct ServiceLock {
    // 关闭描述符即释放内核锁，崩溃时由操作系统承担相同的释放动作。
    _file: File,
    _layout: Option<File>,
}

// 内核的 EAGAIN 仍进入结构化错误链；只有 download.lock 的非阻塞加锁使用此提示。
#[derive(Debug, thiserror::Error)]
#[error("下载服务正被另一个实例使用，请先退出该实例")]
struct LockBusy(#[source] io::Error);

// 占用提示已经给出对象和操作；其他错误保留下载库原来的 I/O 分类。
pub(super) fn io_context(error: &io::Error) -> &'static str {
    if error.get_ref().is_some_and(|source| source.is::<LockBusy>()) { "" } else { "下载参数或文件操作失败: " }
}

impl ServiceLock {
    /// 下载资料保存在 task_cache 的私有任务目录，不对不相关的自定义配置目录施加限制。
    pub(super) fn for_user() -> io::Result<Self> {
        // 独立调用下载库时同样需要阻止存储迁移，租约与服务锁一起释放。
        let layout = super::super::filesystem::locations::storage_session(false)?;
        let root = UserDirs::current()?.open_data_dir()?;
        let mut lock = Self::acquire(&root)?;
        lock._layout = Some(layout);
        Ok(lock)
    }

    pub(super) fn acquire(directory: &File) -> io::Result<Self> {
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        // 只对自己独占创建的 inode 信任初始权限，已有锁另行从固定描述符核对。
        let fd = match openat(directory, "download.lock", flags, Mode::from_raw_mode(0o600)) {
            Ok(fd) => File::from(fd),
            Err(Errno::EXIST) => existing_lock(directory)?,
            Err(e) => return Err(e.into()),
        };
        // 不删锁文件，避免后来者在相同路径的不同 inode 上取到第二把锁。
        flock(&fd, FlockOperation::NonBlockingLockExclusive).map_err(|error| match error {
            Errno::WOULDBLOCK => io::Error::new(io::ErrorKind::WouldBlock, LockBusy(error.into())),
            other => io::Error::from(other),
        })?;
        Ok(Self { _file: fd, _layout: None })
    }
}

fn denied(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, message)
}

/// 离线迁移与下载宿主共用同一个锁 inode，直到活动索引完成切换。
pub(crate) fn lock_for_migration(directory: &File) -> io::Result<File> {
    match ServiceLock::acquire(directory) {
        Ok(service) => Ok(service._file),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
            Err(io::Error::other(crate::UiIssue::new("STORAGE_DOWNLOAD_SERVICE_BUSY", "下载服务正在使用原目录，请先退出其他实例")))
        }
        Err(error) => Err(error),
    }
}

/// O_PATH 不激活设备，再经核准的 FD 打开普通锁文件。
fn existing_lock(parent: &File) -> io::Result<File> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pin = File::from(openat(parent, "download.lock", flags, Mode::empty())?);
    let info = pin.metadata()?;
    let uid = rustix::process::geteuid().as_raw();
    if !info.is_file() || info.nlink() != 1 || info.uid() != uid || info.mode() & 0o077 != 0 {
        return Err(denied("下载锁的类型、链接数、权限或所有者异常"));
    }
    // 在原描述符代表的同一普通 inode 上获得可加写锁的访问模式。
    let reopened = rustix::fs::open(descriptor(&pin), OFlags::RDWR | OFlags::CLOEXEC, Mode::empty())?;
    Ok(File::from(reopened))
}
