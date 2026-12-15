//! 类别锁固定在最终发布根；小写旧库仅在迁移真实安装时打开，永不新建。

use super::{kind::Kind, layout, library::Library};
use crate::server::filesystem::{UserDirs, open_child, open_existing};
use rustix::{
    fs::{AtFlags, unlinkat},
    io::Errno,
};
use std::{
    fs::{File, TryLockError},
    io,
    path::{Path, PathBuf},
};

fn lock(directory: &File, kind: Kind) -> io::Result<()> {
    directory.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => {
            let issue = crate::UiIssue::new("VERSION_LIBRARY_BUSY", format!("另一个 {} 操作正在进行", kind.label()))
                .param("kind", kind.label().into());
            io::Error::new(io::ErrorKind::WouldBlock, issue)
        }
        TryLockError::Error(error) => error,
    })
}

// 绝对路径可能被上层改名或链接换绑；持有的 FD 单独不能证明仍指向活动库。
fn attached(path: &Path, held: &File) -> io::Result<()> {
    if layout::identity(&open_existing(path)?)? != layout::identity(held)? {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "操作期间组件库根目录已被替换"));
    }
    Ok(())
}

// 清理只借用原类别锁。
// Library::lock 会重放安装意图并创建目录，不适用于复核。
pub(super) struct CacheLease {
    path: PathBuf,
    directory: File,
}

impl CacheLease {
    pub(super) fn acquire(cache: &Path, kind: Kind) -> io::Result<Self> {
        let data = cache.parent().ok_or_else(|| io::Error::other("缓存缺少数据根"))?;
        let directory = layout::root_dir(&open_existing(data)?, kind.installed_directory())?;
        lock(&directory, kind)?;
        let held = Self { path: data.join(kind.installed_directory()), directory };
        held.attached()?;
        Ok(held)
    }

    pub(super) fn attached(&self) -> io::Result<()> {
        attached(&self.path, &self.directory)
    }
}

/// parent 钉住顶层目录；即使旧根随后变空，也不能按一个重新解析的父路径执行清理。
pub(super) struct Legacy {
    pub(super) path: PathBuf,
    pub(super) directory: File,
    parent: File,
    kind: Kind,
}

impl Legacy {
    fn lock_existing(library: &Library, parent: File, mut path: PathBuf) -> io::Result<Option<Self>> {
        let kind = library.kind;
        // 新类别可继续用持久标识作目录名，此时没有需要独立锁定的旧根。
        if kind.id() == kind.installed_directory() {
            return Ok(None);
        }
        // 仅 ENOENT 代表全新布局；不可读目录、链接和大小写别名不能当作空旧根。
        let directory = match layout::root_dir(&parent, kind.id()) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            found => found?,
        };
        // 若旧名称实际是发布根或新根的别名，不能再取第二把锁，更不能在释放时 rmdir。
        layout::distinct(&directory, &library.published_root)?;
        lock(&directory, kind)?;
        path.push(kind.id());
        Ok(Some(Self { path, directory, parent, kind }))
    }

    fn prune(&self) -> io::Result<()> {
        attached(&self.path, &self.directory)?;
        // rmdir 由内核原子检查是否为空；暂停正文、未识别的缓存和手工安装一律不动。
        match unlinkat(&self.parent, self.kind.id(), AtFlags::REMOVEDIR) {
            Ok(()) => self.parent.sync_all(),
            Err(Errno::NOTEMPTY | Errno::EXIST | Errno::BUSY) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for Legacy {
    fn drop(&mut self) {
        // 清理不是发布的提交点。同步失败不改变下载结果，下次取得锁时仍可再试。
        if let Err(error) = self.prune() {
            crate::logging::business::recovery(self.kind.id(), None, &format!("整理旧工作目录失败：{error}"));
        }
    }
}

impl Library {
    pub(super) fn lock_published(kind: Kind) -> io::Result<(Self, File, PathBuf)> {
        let lease = crate::server::filesystem::locations::writer_session()?;
        let dirs = UserDirs::current()?;
        let data = dirs.open_data_dir()?;
        dirs.open_config_dir(&data)?;
        let published_root = open_child(&data, Path::new(kind.installed_directory()))?;
        data.sync_all()?;
        lock(&published_root, kind)?;
        let root = dirs.data_dir();
        let library = Self { published_path: root.join(kind.installed_directory()), published_root, kind, legacy: None, _layout: lease };
        library.roots_attached()?;
        Ok((library, data, root))
    }

    pub(super) fn lock(kind: Kind) -> io::Result<Self> {
        let (mut library, data, root) = Self::lock_published(kind)?;
        // 已存在的旧库也需持锁再迁移；下载缓存不参与类别间互斥。
        library.legacy = Legacy::lock_existing(&library, data, root)?;
        library.roots_attached()?;
        // 事务可能已提交、意图文件却没来得及解绑；
        // 仅在拿到类别锁后清理已结清的发布。
        super::registry::settle(kind)?;
        Ok(library)
    }

    // 提交前需要重新核对发布根和缓存根的活动名字。
    pub(super) fn roots_attached(&self) -> io::Result<()> {
        attached(&self.published_path, &self.published_root)?;
        if let Some(old) = &self.legacy {
            attached(&old.path, &old.directory)?;
        }
        Ok(())
    }
}
