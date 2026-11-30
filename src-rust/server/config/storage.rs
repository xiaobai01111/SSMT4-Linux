//! 配置和备份共用持锁的磁盘访问。临时文件与目标位于同一目录，只有完整写入的数据可以发布。

use super::super::filesystem::descriptor;
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Error, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

/// 各进程分别打开同一目录，再取得排他锁，使读、改、写成为一个操作。
pub(super) fn lock_directory(root: &Path) -> io::Result<File> {
    // 正式目录已在路径选择时创建；目录消失或换成链接时不能静默重建。
    let fd = openat2(CWD, root, OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty(), ResolveFlags::NO_SYMLINKS);
    let directory = super::at_path(root, fd.map(File::from).map_err(Into::into))?;
    super::at_path(root, directory.lock())?;
    Ok(directory)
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

/// 首次加载才允许生成新文件；备份和恢复始终要求源文件真实存在。
pub(in crate::server) fn read_optional(path: &Path) -> io::Result<Option<String>> {
    match read_file(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn sync_directory(path: &Path) -> io::Result<()> {
    let directory = File::open(path)?;
    directory.sync_all()
}

/// .tmp 是持锁写入专用的暂存位置。上次进程意外退出时，残片可在下次写入前安全移除。
fn clear_stage(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// 常规写入失败立即清理暂存文件。若清理本身失败，调用者仍能看到最初的失败原因。
fn discard_failed_stage(stage: &Path, error: Error) -> Error {
    match clear_stage(stage) {
        Ok(()) => error,
        Err(cleanup) => Error::new(error.kind(), format!("{error}，清理暂存文件失败: {cleanup}")),
    }
}

pub(in crate::server) fn replace(path: &Path, text: &str) -> io::Result<()> {
    let stage = path.with_added_extension("tmp");
    clear_stage(&stage)?;
    let mut options = OpenOptions::new();
    let private = options.create_new(true).write(true).mode(0o600);
    let mut file = super::at_path(&stage, private.open(&stage))?;
    let flushed = file.write_all(text.as_bytes()).and_then(|()| file.sync_all());
    // rename 是提交点。写入、同步或发布失败时仍可读取完整原文件。
    let published = flushed.and_then(|()| fs::rename(&stage, path));
    super::at_path(&stage, published.map_err(|error| discard_failed_stage(&stage, error)))
}
