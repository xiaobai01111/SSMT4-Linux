//! 配置和备份共用持锁的磁盘访问。临时文件与目标位于同一目录，只有完整写入的数据可以发布。

use super::super::filesystem::{descriptor, ensure_writable_mount, published_unsynced, restore_at, write_at};
use rustix::{
    fs::{AtFlags, Mode, OFlags, openat, statat, unlinkat},
    io::Errno,
};
use std::{
    fs::File,
    io::{self, Read, Write},
    path::Path,
};

/// 独立打开已核验的目录句柄，不能用共享同一 flock 所有者的 dup 代替。
pub(super) fn lock_directory(root: &File) -> io::Result<File> {
    let result = || {
        let directory = File::from(openat(root, ".", OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty())?);
        directory.lock()?;
        Ok(directory)
    };
    super::at_path(Path::new("config"), result())
}

/// 令牌共享布局租约和配置锁；回调返回前两个守卫都不能释放。
pub(super) fn with_user_directory<T>(operation: impl FnOnce(&File) -> io::Result<T>) -> io::Result<T> {
    let config = super::Config::for_user()?;
    let directory = lock_directory(config.directory_handle())?;
    operation(&directory)
}

/// 普通文件才可用作配置或备份，目录、符号链接和管道不能当作缺失文件。
pub(in crate::server) fn read_file(path: &Path) -> io::Result<String> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pinned = File::from(rustix::fs::open(path, flags, Mode::empty())?);
    if !pinned.metadata()?.is_file() {
        return Err(super::invalid("配置路径必须是普通文件"));
    }
    // 读取固定的普通文件，路径若被同时替换不会跨越配置作用域。
    let mut file = File::open(descriptor(&pinned))?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(text)
}
/// 允许配置缺失；备份和恢复的源文件则始终要求存在。
pub(in crate::server) fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match read_file(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 路径由持锁的配置调用方提供；读者使用它，写者始终以同一父目录和末级文件名发布。
pub(in crate::server) type Target<'a> = (&'a File, &'a Path);
pub(in crate::server) const PUBLISHED_UNSYNCED: &str = "CONFIG_PUBLISHED_UNSYNCED";
pub(in crate::server) const READ_ONLY: &str = "CONFIG_READ_ONLY";

pub(super) fn read_only(error: io::Error) -> io::Error {
    // 暂存清理失败时底层会保留错误类别，但不再保留原始 errno。
    if error.kind() != io::ErrorKind::ReadOnlyFilesystem || crate::UiIssue::from_io(&error).is_some() {
        return error;
    }
    io::Error::new(error.kind(), crate::UiIssue::new(READ_ONLY, "配置目录所在的文件系统为只读。恢复写入权限后再试。"))
}

pub(super) fn ensure_writable(parent: &File) -> io::Result<()> {
    ensure_writable_mount(parent).map_err(read_only)
}

pub(in crate::server) fn replace(target: Target<'_>, text: &str) -> io::Result<()> {
    ensure_writable(target.0)?;
    replace_prechecked(target, text).map_err(read_only)
}

// 多阶段写入方已经在准备凭据或写入数据库之前检查了挂载。
pub(super) fn replace_prechecked(target: Target<'_>, text: &str) -> io::Result<()> {
    publish(target, text, false)
}

/// 状态探测不跟随链接；不存在的令牌无需写入挂载。
pub(super) fn remove_token(parent: &File, name: &str) -> io::Result<()> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => ensure_writable(parent)?,
        Err(Errno::NOENT) => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    match unlinkat(parent, name, AtFlags::empty()) {
        Ok(()) | Err(Errno::NOENT) => Ok(()),
        Err(error) => Err(read_only(error.into())),
    }
}

pub(super) fn restore(target: Target<'_>, text: &str) -> io::Result<()> {
    publish(target, text, true)
}

fn publish((parent, path): Target<'_>, text: &str, restoring: bool) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| super::invalid("配置文件名为空"))?;
    let body = |file: &mut File| file.write_all(text.as_bytes());
    let result = if restoring { restore_at(parent, name, body) } else { write_at(parent, name, body) };
    result.map_err(|error| {
        if !published_unsynced(&error) {
            return error;
        }
        // 文件名已经发布；不能把目录同步失败说成未保存，也不能结算恢复点。
        let issue = crate::UiIssue::new(PUBLISHED_UNSYNCED, "新内容已写入，但无法确认断电后能否保留。请重新查看当前设置，不要重复保存。");
        io::Error::new(error.kind(), issue)
    })
}
