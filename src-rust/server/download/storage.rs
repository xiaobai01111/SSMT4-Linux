//! 暂存目录与目标位于同一卷，发布之前所有字节只写入任务私有的普通文件。

use super::super::{
    filesystem::{descriptor, storage_volume},
    task_cache,
};
use rustix::fs::{AtFlags, Mode, OFlags, RenameFlags, ResolveFlags, fstatvfs, openat, openat2, renameat_with, statat, unlinkat};
use rustix::io::Errno;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use tempfile::Builder;

pub(super) type Identity = (u64, u64);

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    let stat = file.metadata()?;
    Ok((stat.dev(), stat.ino()))
}

fn conflict(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// 打开时绑定父目录。原始路径仅用于检查重挂载或被替换的目录。
pub(super) struct Target {
    /// 同步和改名都使用以读方式打开的目录描述符。
    parent: File,
    path: PathBuf,
    /// Linux 叶名以原始字节保留。
    leaf: OsString,
}

impl Target {
    /// 固定实际所在目录，拒绝符号链接构成的根路径。
    pub(super) fn anchor(path: &Path) -> io::Result<Self> {
        super::validate_target(path)?;
        let base = path.parent().ok_or_else(|| conflict("目标缺少父目录"))?;
        let parent = task_cache::open_business_path(base)?;
        let leaf = path.file_name().ok_or_else(|| conflict("目标缺少文件名"))?.to_owned();
        Ok(Self { parent, path: path.to_owned(), leaf })
    }

    /// 同一父目录的多个路径别名共享一个占用键。
    pub(super) fn location(&self) -> io::Result<(Identity, OsString)> {
        Ok((self.parent_identity()?, self.leaf.clone()))
    }

    pub(super) fn parent_identity(&self) -> io::Result<Identity> {
        identity(&self.parent)
    }

    pub(super) fn matches_location(&self, expected: &(Identity, OsString)) -> io::Result<bool> {
        Ok(self.leaf == expected.1 && storage_volume::matches(&self.parent, expected.0)?)
    }

    pub(super) fn parallel_names(&self) -> bool {
        super::destination::parallel_names(&self.parent)
    }

    /// 悬空链接亦占用文件名，发布步骤仍会再次向内核请求无覆盖。
    pub(super) fn vacant(&self) -> io::Result<()> {
        match statat(&self.parent, &self.leaf, AtFlags::SYMLINK_NOFOLLOW) {
            Err(Errno::NOENT) => Ok(()),
            Err(error) => Err(error.into()),
            Ok(_) => Err(io::Error::new(io::ErrorKind::AlreadyExists, "下载目标已存在")),
        }
    }

    /// 只检查当前快照；真正的写入、同步和改名仍须分别报告失败。
    pub(super) fn check_space(&self, amount: u64) -> io::Result<()> {
        let stat = fstatvfs(&self.parent)?;
        if stat.f_frsize == 0 || stat.f_bavail > stat.f_blocks {
            return Err(conflict("文件系统报告了无效容量"));
        }
        let available = stat.f_bavail.checked_mul(stat.f_frsize).ok_or_else(|| conflict("文件系统容量超过 u64 字节范围"))?;
        if available < amount {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "目标卷空间不足"));
        }
        Ok(())
    }
}

/// 文件与暂存目录的描述符贯穿整次传输。取消后可以保留可核对的对象。
pub(super) struct Stage {
    file: File,
    // 重新接管的暂存仍沿用原代在回执中使用的数值身份。
    data_id: Identity,
    directory: File,
    name: OsString,
}

impl Stage {
    /// 私有目录的注册从两层目录项都成功同步后开始。
    pub(super) fn allocate(target: &Target) -> io::Result<Self> {
        target.vacant()?;
        let folder = Builder::new()
            .prefix(".ssmt4-download-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(descriptor(&target.parent))?;
        let name = folder.path().file_name().ok_or_else(|| conflict("暂存目录缺少文件名"))?.to_owned();
        // 独占创建使现存的链接或普通文件都无法成为新任务数据。
        let directory = open_directory(&target.parent, &name)?;
        let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let file = File::from(openat(&directory, "data", flags, Mode::from_raw_mode(0o600))?);
        let data_id = identity(&file)?;
        directory.sync_all()?;
        target.parent.sync_all()?;
        // 创建失败时 TempDir 清理未交付的对象。
        // 登记之后文件属于任务，等待显式发布。
        let _kept = folder.keep();
        Ok(Self { file, data_id, directory, name })
    }

    pub(super) fn file(&self) -> &File {
        &self.file
    }

    pub(super) fn registered_data_identity(&self) -> Identity {
        self.data_id
    }

    /// 定位写不共享文件游标，短写由 write_all_at 补齐。
    pub(super) fn write_at(&self, offset: u64, bytes: &[u8]) -> io::Result<()> {
        self.file.write_all_at(bytes, offset)
    }

    /// 重新校对目录及文件名仍指向取得的对象，避免错把后来创建的文件交给用户。
    fn check_links(&self, target: &Target) -> io::Result<()> {
        let current = Target::anchor(&target.path)?;
        let stage_dir = open_directory(&target.parent, &self.name)?;
        if current.location()? != target.location()? || identity(&stage_dir)? != identity(&self.directory)? {
            return Err(conflict("目标父目录或暂存目录的身份已变"));
        }
        // 对名字执行 NOFOLLOW 检查，另外与始终持有的 FD 做身份比对。
        let stat = statat(&self.directory, "data", AtFlags::SYMLINK_NOFOLLOW)?;
        if (stat.st_dev, stat.st_ino) != identity(&self.file)? || stat.st_nlink != 1 {
            return Err(conflict("暂存数据的文件身份或链接数已变"));
        }
        Ok(())
    }

    /// 解绑正文时以原暂存目录为锚，同时复核目标及两层名字仍属于原代。
    pub(super) fn cleanup_parent(&self, target: &Target) -> io::Result<&File> {
        self.check_links(target)?;
        Ok(&self.directory)
    }

    /// rename 的两个目录都由任务持有，跨挂载或不支持操作将原样报错。
    pub(super) fn publish(&self, target: &Target) -> io::Result<()> {
        self.file.sync_all()?;
        self.rename_data(target)?;
        // 目标已可见。后续失败必须交给发布恢复流程，不能重新下载并覆盖该名字。
        self.directory.sync_all()?;
        target.parent.sync_all()?;
        unlinkat(&target.parent, &self.name, AtFlags::REMOVEDIR)?;
        target.parent.sync_all()
    }
}

fn open_directory(parent: &File, name: &OsStr) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(File::from(openat2(parent, name, flags, Mode::empty(), local_resolution())?))
}

// 允许目标父目录位于独立磁盘，进入暂存目录和正文时拒绝子挂载。
fn local_resolution() -> ResolveFlags {
    ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS
}

impl Target {
    /// 日志保留原始目标路径字节，重开时还需比较实际父目录身份。
    pub(super) fn path(&self) -> &Path {
        &self.path
    }

    /// 用 O_PATH 先核准类型，避免接管错误路径时激活设备或阻塞于 FIFO。
    pub(super) fn final_file(&self) -> io::Result<File> {
        let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let handle = File::from(openat(&self.parent, &self.leaf, flags, Mode::empty())?);
        let stat = handle.metadata()?;
        if !stat.is_file() || stat.nlink() != 1 {
            return Err(conflict("最终目标不是预期的单链接普通文件"));
        }
        let file = File::open(descriptor(&handle))?;
        Ok(file)
    }

    /// 改名后目标目录自身需要到达持久点，才能完成发布事务。
    pub(super) fn sync(&self) -> io::Result<()> {
        self.parent.sync_all()
    }
}

impl Stage {
    pub(super) fn name(&self) -> &OsStr {
        &self.name
    }

    /// 每个暂存代将目录和数据两个 inode 分别登记。
    pub(super) fn directory_identity(&self) -> io::Result<Identity> {
        identity(&self.directory)
    }

    /// 只可指定已登记的私有叶名，即使日志损坏也不能逃出目标父目录。
    pub(super) fn reopen(target: &Target, name: &OsStr, ids: (Identity, Identity)) -> io::Result<Self> {
        let stage = Self::pin(target, name, ids)?;
        // 从已经核对的文件描述符重开可写 FD，避免重新查询名字时换了 inode。
        let flags = OFlags::RDWR | OFlags::CLOEXEC;
        let writable = File::from(rustix::fs::open(descriptor(&stage.file), flags, Mode::empty())?);
        Ok(Self { file: writable, ..stage })
    }

    /// 盘点只需要原对象的元数据，无需申请正文写权限。
    pub(super) fn pin(target: &Target, name: &OsStr, ids: (Identity, Identity)) -> io::Result<Self> {
        use std::os::unix::ffi::OsStrExt;
        let bytes = name.as_bytes();
        if !bytes.starts_with(b".ssmt4-download-") || bytes.contains(&b'/') {
            return Err(conflict("暂存目录记录不是有效私有叶名"));
        }
        // 以已固定的父目录为起点，逐层 NOFOLLOW 打开已登记的文件。
        let directory = open_directory(&target.parent, name)?;
        let handle =
            File::from(openat2(&directory, "data", OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty(), local_resolution())?);
        let stage = Self { directory, file: handle, data_id: ids.1, name: name.to_owned() };
        stage.validate_owner(ids)?;
        Ok(stage)
    }

    pub(super) fn pin_for_cleanup(target: &Target, name: &OsStr, ids: (Identity, Identity)) -> io::Result<Option<Self>> {
        // ENOENT 只说明已选叶不存在。若暂存目录仍在，须另外排除同名替换目录。
        match Self::pin(target, name, ids) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => match open_directory(&target.parent, name) {
                Ok(dir) if storage_volume::matches(&dir, ids.0)? => Ok(None),
                Ok(_) => Err(conflict("暂存目录已被替换")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            },
            result => result.map(Some),
        }
    }

    fn validate_owner(&self, ids: (Identity, Identity)) -> io::Result<()> {
        let directory = self.directory.metadata()?;
        let file = self.file.metadata()?;
        let uid = rustix::process::geteuid().as_raw();
        if !storage_volume::matches(&self.directory, ids.0)? || !storage_volume::matches(&self.file, self.data_id)? {
            return Err(conflict("暂存身份与持久记录不同"));
        }
        if file.uid() != uid || directory.uid() != uid || file.nlink() != 1 || !file.is_file() {
            return Err(conflict("暂存对象的类型、链接数或所有者已变化"));
        }
        if (directory.mode() | file.mode()) & 0o077 != 0 {
            return Err(conflict("暂存对象已对其他用户开放"));
        }
        Ok(())
    }
}

impl Stage {
    /// 安装已终结才清理本代数据。崩溃可能只留下已知的空目录或完全没有暂存名。
    pub(super) fn discard(target: &Target, name: &OsStr, ids: (Identity, Identity)) -> io::Result<()> {
        match Self::reopen(target, name, ids) {
            Ok(stage) => {
                stage.check_links(target)?;
                unlinkat(&stage.directory, "data", AtFlags::empty())?;
                stage.directory.sync_all()?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        Self::sync_after_rename(target, name, ids.0)
    }

    /// 重启时可能只剩最终名。仅回收仍属于该次发布的空暂存目录。
    pub(super) fn sync_after_rename(target: &Target, name: &OsStr, expected: Identity) -> io::Result<()> {
        match open_directory(&target.parent, name) {
            Ok(dir) if storage_volume::matches(&dir, expected)? => {
                // 已改名的注册目录只准删除空目录，未知内容或身份变化原样返回错误。
                dir.sync_all()?;
                target.sync()?;
                unlinkat(&target.parent, name, AtFlags::REMOVEDIR)?;
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(conflict("发布后的暂存目录身份不同")),
        }
        target.sync()
    }

    /// 两侧目录句柄均已验证；已存在最终名由内核原子拒绝。
    pub(super) fn rename_data(&self, target: &Target) -> io::Result<()> {
        self.check_links(target)?;
        renameat_with(&self.directory, "data", &target.parent, &target.leaf, RenameFlags::NOREPLACE)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn publication_refuses_occupied_names_and_rebound_directories() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("destination");
        fs::create_dir(&base)?;
        let path = base.join("file");
        let target = Target::anchor(&path)?;
        let stage = Stage::allocate(&target)?;
        stage.write_at(0, b"new")?;
        use std::io::Write;
        File::create_new(&path)?.write_all(b"original")?;
        assert_eq!(stage.publish(&target).unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        let untouched = fs::read(&path)?;
        assert_eq!(untouched, b"original");
        let moved = fs::rename(&base, dir.path().join("old"));
        moved.map_err(|e| io::Error::new(e.kind(), format!("替换测试父目录失败：{e}")))?;
        fs::create_dir(&base)?;
        assert!(stage.publish(&target).is_err());
        assert!(!path.exists());
        symlink(dir.path().join("old"), base.join("link"))?;
        assert!(Target::anchor(&base.join("link/file")).is_err());
        Ok(())
    }
}
