//! 严格回读只能打开私有副本。即使是只读 Electron 请求，也可能改写 LevelDB 文件。
use super::super::{
    identity::{Endpoint, Profile},
    payload::Records,
    worker,
};
use crate::server::{
    filesystem::{descriptor, open_existing},
    metadata::invalid,
};
use rustix::{
    fs::{Dir, FileType, Mode, OFlags, ResolveFlags, openat2},
    io::Errno,
};
use std::{
    ffi::CStr,
    fs::{self, File},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

// 只复制应用适配器读取的两类存储；Cookie、缓存与调试套接字都不属于探查输入。
pub(in crate::server::metadata::browser) const STORAGE: [&str; 2] = ["IndexedDB", "Local Storage"];
const LOCAL: ResolveFlags = ResolveFlags::NO_XDEV.union(ResolveFlags::NO_SYMLINKS);
const DIRECTORY: OFlags = OFlags::RDONLY.union(OFlags::DIRECTORY).union(OFlags::CLOEXEC);

// 换代后只有实际 Chromium 文件形状才允许探查，结果仍须核对所有已登记来源。
pub(super) fn recognizable_storage(profile: &Profile) -> bool {
    let held = profile.held_path();
    held.join("Local State").symlink_metadata().is_ok_and(|stat| stat.is_file())
        && STORAGE.iter().any(|name| held.join(name).symlink_metadata().is_ok_and(|stat| stat.is_dir()))
}

// 输入和副本分别固定；副本的临时 inode 不是原档案的逻辑身份。
pub(in crate::server::metadata::browser) fn snapshot(endpoint: Endpoint<'_>) -> io::Result<Records> {
    let source = endpoint.profile.open_handoff()?;
    let scratch = tempfile::tempdir()?;
    let profile = Profile::staged(scratch.path().into(), endpoint.profile.identity.clone(), open_existing(scratch.path())?);
    let result = sample(endpoint, &source, &profile);
    // 即使探查失败也复核副本；路径被替换时不能按该名字递归清理。
    let attachment = profile.verify_handoff();
    if attachment.is_err() {
        drop(scratch.keep());
    }
    result.and_then(|records| attachment.map(|()| records))
}

fn sample(endpoint: Endpoint<'_>, source: &File, copy: &Profile) -> io::Result<Records> {
    let held = copy.held_path();
    for name in STORAGE {
        let storage = openat2(source, name, DIRECTORY, Mode::empty(), LOCAL).map(Some).or_else(allow_missing)?;
        if let Some(directory) = storage {
            copy_tree(&File::from(directory), &held.join(name))?;
        }
    }
    // 先让隔离进程读副本，再复核原目录名，避免交付另一代档案的读数。
    let records = worker::run(Endpoint { profile: copy, ..endpoint }, None)?;
    endpoint.profile.verify_handoff()?;
    Ok(records)
}

// 只有真正缺失时可以不复制；权限错误、挂载点和链接都要拒绝。
fn allow_missing<T>(error: Errno) -> Result<Option<T>, Errno> {
    if error == Errno::NOENT { Ok(None) } else { Err(error) }
}

// 目标树始终由本次临时目录独占，文件名只从已固定的源目录读取。
fn copy_tree(source: &File, destination: &Path) -> io::Result<()> {
    fs::create_dir(destination)?;
    for entry in Dir::read_from(source)? {
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            copy_entry(source, name, &destination.join(std::ffi::OsStr::from_bytes(name.to_bytes())))?;
        }
    }
    Ok(())
}

// 先以 O_PATH 固定普通文件再打开复制，设备和管道不会成为读取源。
fn copy_entry(source: &File, name: &CStr, destination: &Path) -> io::Result<()> {
    let pinned = File::from(openat2(source, name, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), LOCAL)?);
    match FileType::from_raw_mode(pinned.metadata()?.mode()) {
        FileType::Directory => copy_tree(&File::open(descriptor(&pinned))?, destination),
        FileType::RegularFile => fs::copy(descriptor(&pinned), destination).map(drop),
        _ => Err(invalid("Chromium 存储目录含有不可核验的条目")),
    }
}
