//! 在同一挂载点内固定单个条目。任务缓存和玩家工作区分别决定自己的写权限要求。
use super::descriptor;
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use rustix::io::Errno;
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};

// 只允许同一层的实际条目，禁止符号链接和跨挂载解析。
const LOCAL: ResolveFlags = ResolveFlags::NO_XDEV.union(ResolveFlags::NO_SYMLINKS).union(ResolveFlags::BENEATH);

pub(crate) fn open_local_dir(parent: &File, name: &OsStr, check: impl FnOnce(&Metadata) -> io::Result<()>) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let dir = File::from(openat2(parent, local_leaf(name)?, flags, Mode::empty(), LOCAL)?);
    check(&dir.metadata()?)?;
    Ok(dir)
}

pub(crate) fn local_leaf(name: &OsStr) -> io::Result<&OsStr> {
    let path = Path::new(name);
    if path.file_name() != Some(path.as_os_str()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "缓存条目必须是单一文件名"));
    }
    Ok(path.as_os_str())
}

// 保留既有 ErrorKind 与文案；盘点可以只跳过无法确权的对象，绝不吞掉真正的磁盘错误。
#[derive(Debug, thiserror::Error)]
#[error("缓存记录必须是独立普通文件")]
pub(crate) struct RecordNotRegular;

// 归属判断和空间计量都使用同一描述符；绑定挂载也不能将记录引到任务目录外。
pub(crate) fn open_local_file(dir: &File, name: &OsStr, check: impl FnOnce(&Metadata) -> io::Result<()>) -> io::Result<Option<File>> {
    open_regular_file(FileSource::Local(dir), name, check)
}

#[derive(Clone, Copy)]
pub(super) enum FileSource<'a> {
    Local(&'a File),
    Installed(&'a File),
}

impl FileSource<'_> {
    // 只读安装树可由包管理器通过硬链接部署。缓存、开发目录和可写安装树仍须独占文件。
    fn accepts(self, pinned: &File, links: u64) -> io::Result<bool> {
        match (self, links) {
            (_, 1) => Ok(true),
            (Self::Installed(_), 2..) => super::space::read_only_mount(pinned),
            _ => Ok(false),
        }
    }
}

pub(super) fn open_regular_file(
    source: FileSource<'_>,
    name: &OsStr,
    check: impl FnOnce(&Metadata) -> io::Result<()>,
) -> io::Result<Option<File>> {
    let (FileSource::Local(dir) | FileSource::Installed(dir)) = source;
    // 先以 O_PATH 核对文件类型，避免打开设备或阻塞于 FIFO。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pinned: File = match openat2(dir, local_leaf(name)?, flags, Mode::empty(), LOCAL) {
        Ok(fd) => fd.into(),
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = pinned.metadata()?;
    if !meta.is_file() || !source.accepts(&pinned, meta.nlink())? {
        return Err(io::Error::other(RecordNotRegular));
    }
    // 从固定句柄重新打开之前应用调用方的所有权检查。
    check(&meta)?;
    let file = File::open(descriptor(&pinned))?;
    Ok(Some(file))
}
