//! 组件解包可以包含链接；枚举仅量度固定树中的条目，
//! 绝不随链接进入其他目录。

use crate::server::{filesystem::descriptor, task_cache};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

pub(super) fn visit((base, root): (&Path, &File), mut observe: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        let mut directory = root.try_clone()?;
        // 逐级拒绝链接和绑定挂载，只保留当前路径上的目录句柄。
        for name in &relative {
            directory = task_cache::local_child(&directory, name)?;
        }
        for item in fs::read_dir(descriptor(&directory))? {
            let name = item?.file_name();
            let file = pin(&directory, &name)?;
            let path = relative.join(name);
            if file.metadata()?.is_dir() {
                pending.push(path);
            } else {
                observe(base.join(path), &file)?;
            }
        }
    }
    Ok(())
}

fn pin(parent: &File, name: &std::ffi::OsStr) -> io::Result<File> {
    // O_PATH 不激活特殊文件，末端链接的大小来自链接本身。
    let flags = OFlags::PATH | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    Ok(openat2(parent, name, flags, Mode::empty(), resolve)?.into())
}
