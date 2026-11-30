//! 恢复凭据只指向私有目录。计量叶子时固定句柄，不随链接或挂载离开恢复区。

use crate::server::filesystem::descriptor;
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

const LOCAL: ResolveFlags = ResolveFlags::NO_XDEV.union(ResolveFlags::NO_SYMLINKS).union(ResolveFlags::BENEATH);

pub(super) fn walk(root: &File, path: &Path, mut observe: impl FnMut(PathBuf, &File) -> io::Result<()>) -> io::Result<()> {
    // 保存相对分量，逐个目录计量，避免大目录同时持有大量描述符。
    let mut remaining = vec![PathBuf::new()];
    while let Some(relative) = remaining.pop() {
        let directory = branch(root, &relative)?;
        // 空目录本身也是恢复标记，可以直接按其分配空间计量。
        observe(path.join(&relative), &directory)?;
        for entry in fs::read_dir(descriptor(&directory))? {
            let name = entry?.file_name();
            // 末端链接只定位链接本身，打开特殊文件也不会阻塞盘点。
            let child = super::cache::pin(&directory, Path::new(&name))?;
            let relative = relative.join(name);
            if child.metadata()?.is_dir() {
                remaining.push(relative);
            } else {
                observe(path.join(relative), &child)?;
            }
        }
    }
    Ok(())
}

fn branch(root: &File, relative: &Path) -> io::Result<File> {
    // 重开路径只允许从已验证目录向下；换成链接或挂载后保留现场。
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let local = if relative.as_os_str().is_empty() { Path::new(".") } else { relative };
    Ok(openat2(root, local, flags, Mode::empty(), LOCAL)?.into())
}
