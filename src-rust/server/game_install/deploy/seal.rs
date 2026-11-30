//! 冻结完整树的名称及身份。封印只用于发现已验内容之后的换绑，不能替代来源摘要或 CRC。

use super::{conflict, disk};
use crate::server::{filesystem::descriptor, task_cache};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

pub(super) type Seal = [u8; 32];

// 元数据零碎且名称可能共享前缀；
// 长度分隔后不必保留整棵树的路径表。
fn stamp(hash: &mut Sha256, m: &fs::Metadata, path: &Path) {
    let name = path.as_os_str().as_bytes();
    hash.update((name.len() as u64).to_le_bytes());
    hash.update(name);
    // mtime 可能被下载程序显式恢复，ctime 仍会标出原地写入与权限变化。
    for value in
        [m.dev(), m.ino(), u64::from(m.mode()), m.len(), m.mtime() as u64, m.mtime_nsec() as u64, m.ctime() as u64, m.ctime_nsec() as u64]
    {
        hash.update(value.to_le_bytes());
    }
}

fn open_dir(root: &File, path: &Path) -> io::Result<File> {
    let mut current = root.try_clone()?;
    for part in path {
        current = task_cache::local_child(&current, part)?;
    }
    Ok(current)
}

// 深树用显式栈，不为每个游戏文件保留描述符。
// 根本身的 ctime 会因正常改名变化，另验其 inode。
struct Walk<'a, F> {
    root: &'a File,
    sync: bool,
    dirs: Vec<PathBuf>,
    member: F,
    hash: Sha256,
}

impl<F: FnMut(&Path, &File, &fs::Metadata) -> io::Result<()>> Walk<'_, F> {
    fn visit(&mut self, prefix: &Path) -> io::Result<()> {
        let dir = open_dir(self.root, prefix)?;
        let names = fs::read_dir(descriptor(&dir))?.map(|item| {
            let item = item?;
            Ok((item.file_name(), item.file_type()?.is_dir()))
        });
        let mut names: Vec<_> = names.collect::<io::Result<_>>()?;
        // readdir 顺序不构成磁盘契约；
        // 同一份封印在重启后也须接受精确一致的候选树。
        names.sort_unstable();
        for (name, directory) in names {
            let path = prefix.join(&name);
            // d_type 只决定尝试哪种固定方式，绝不以枚举给出的类型授权同步。
            if directory {
                self.directory(&dir, path)?;
            } else {
                self.file(&dir, path)?;
            }
        }
        if self.sync {
            dir.sync_all()?;
        }
        Ok(())
    }

    fn directory(&mut self, dir: &File, path: PathBuf) -> io::Result<()> {
        let name = path.file_name().ok_or_else(|| conflict("空目录名"))?;
        let child = task_cache::local_child(dir, name)?;
        stamp(&mut self.hash, &child.metadata()?, &path);
        self.dirs.push(path);
        Ok(())
    }

    fn file(&mut self, dir: &File, path: PathBuf) -> io::Result<()> {
        let name = path.file_name().ok_or_else(|| conflict("空成员名"))?;
        let file = disk::regular(dir, name.as_ref())?;
        // 下载器已同步正文；只有解包写出的新 inode 需要此轮 fsync。
        if self.sync {
            file.sync_all()?;
        }
        let meta = file.metadata()?;
        stamp(&mut self.hash, &meta, &path);
        (self.member)(&path, &file, &meta)
    }
}

pub(super) fn tree(root: &File, sync: bool) -> io::Result<Seal> {
    inspect(root, sync, |_, _, _| Ok(()))
}

// 用与发布封印相同的遍历生成产物摘要，目录、挂载和普通文件的授权规则不会分叉。
pub(super) fn inspect(root: &File, sync: bool, member: impl FnMut(&Path, &File, &fs::Metadata) -> io::Result<()>) -> io::Result<Seal> {
    let mut walk = Walk { root, sync, member, dirs: vec![PathBuf::new()], hash: Sha256::new() };
    while let Some(path) = walk.dirs.pop() {
        walk.visit(&path)?;
    }
    Ok(walk.hash.finalize().into())
}
