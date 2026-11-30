//! 每一级打开实际目录句柄；客户端只读取普通数据文件，不跟随包内链接。

use super::{super::invalid, model};
use crate::server::filesystem::{descriptor, open_child, write_at};
use rustix::fs::{Mode, OFlags, openat};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Write},
    path::Path,
};

/// 每次只打开一个子目录；恢复点和已安装目录共用禁止跟随链接的约定。
pub(super) fn directory(parent: &File, name: &str) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat(parent, name, flags, Mode::empty())?.into())
}

/// 仅将缺失视为可选，权限错误、损坏和链接不能被误报为不存在。
pub(super) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub(super) fn parent<'a>(root: &File, relative: &'a str, create: bool) -> io::Result<(File, &'a str)> {
    // 写入者和读取者复用同一分量规则，绝对路径与上级目录都无法被解析。
    if !relative.split('/').all(model::component) {
        return Err(invalid("游戏数据路径包含非法分量"));
    }
    let mut parts = relative.split('/');
    let leaf = parts.next_back().ok_or_else(|| invalid("缺少文件名"))?;
    let mut dir = root.try_clone()?;
    for part in parts {
        dir = if create { open_child(&dir, Path::new(part))? } else { directory(&dir, part)? };
    }
    Ok((dir, leaf))
}

/// 先以 O_PATH 固定 inode，确认是普通文件后才以读权限重新打开。
pub(super) fn read_data(root: &File, relative: &str, limit: usize) -> io::Result<Vec<u8>> {
    let (parent, leaf) = parent(root, relative, false)?;
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let pinned = File::from(openat(&parent, leaf, flags, Mode::empty())?);
    if !pinned.metadata()?.is_file() {
        return Err(invalid(format!("游戏数据不是普通文件 {relative}")));
    }
    let mut bytes = Vec::new();
    // 多读一个字节区分“恰好达到上限”和“正文已被截断”，不信任先前取得的文件大小。
    let file = File::open(descriptor(&pinned))?;
    file.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(invalid(format!("游戏数据超过限制 {relative}")));
    }
    Ok(bytes)
}

/// 同目录暂存并同步，利用现有写入器拒绝覆盖符号链接和特殊文件。
pub(super) fn write_data(root: &File, relative: &str, bytes: &[u8]) -> io::Result<()> {
    let (parent, leaf) = parent(root, relative, true)?;
    write_at(&parent, OsStr::new(leaf), |file| file.write_all(bytes))
}

/// 上一次进程可能刚创建某级目录就退出；重放需要补同步整条可见路径。
pub(super) fn sync_parents(root: &File, relative: &str) -> io::Result<()> {
    let ancestors = relative.rsplit_once('/').map(|(path, _)| path);
    root.sync_all()?;
    let Some(ancestors) = ancestors else {
        return Ok(());
    };
    let mut dir = root.try_clone()?;
    for part in ancestors.split('/') {
        if !model::component(part) {
            return Err(invalid("游戏数据路径包含非法分量"));
        }
        dir = directory(&dir, part)?;
        dir.sync_all()?;
    }
    Ok(())
}

/// 隐藏暂存区及普通文件均不会参与本机游戏发现。
pub(super) fn folders(root: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in fs::read_dir(descriptor(root))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if entry.file_type()?.is_dir() && model::component(&name) {
            names.push(name);
        }
    }
    names.sort();
    Ok(names)
}
