//! 固定目录的父目录不可改名，只归档其他目录项。

use super::{INDEX, METADATA, binding, user_dir};
use crate::server::filesystem::descriptor;
use rustix::{
    fs::{AtFlags, Mode, OFlags, RenameFlags, mkdirat, openat, renameat_with, unlinkat},
    io::Errno,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

// 标记名保存在目标卷上，用于识别已经写入但尚未提交的副本。
pub(super) fn marker_name(id: &str) -> String {
    format!(".ssmt4-transfer-{id}")
}

/// 只读取已打开的目录；标记不替代源或目标的卷身份。
pub(super) fn marker(directory: &File, id: &str) -> io::Result<bool> {
    let opened = openat(directory, marker_name(id), OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty());
    let file = match opened {
        Err(Errno::NOENT) => return Ok(false),
        result => File::from(result?),
    };
    // 只有长度匹配的普通文件才可能是标记，避免读取设备或过大的伪造标记。
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != id.len() as u64 {
        return Ok(false);
    }
    let reader = File::open(descriptor(&file))?;
    let mut bytes = Vec::with_capacity(id.len());
    // 最多多读一字节；文件在校验后变长也不能通过标记验证。
    reader.take(id.len() as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes == id.as_bytes())
}

// 只有同一计划发布的目标才可清理标记；清理后同步原目录项。
pub(super) fn clear_marker(directory: &File, id: &str) -> io::Result<()> {
    if marker(directory, id)? {
        unlinkat(directory, marker_name(id), AtFlags::empty())?;
        directory.sync_all()?;
    }
    Ok(())
}

// 先列出名字再移动，避免迭代目录时改变遍历结果。
pub(super) fn move_entries(source: &File, target: &File, skip: &[&OsStr]) -> io::Result<()> {
    let names = fs::read_dir(descriptor(source))?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    for name in names {
        if !skip.contains(&name.as_os_str()) {
            renameat_with(source, &name, target, &name, RenameFlags::NOREPLACE)?;
        }
    }
    target.sync_all()?;
    source.sync_all()
}

// 若改名与替换竞争，尽力把身份不符的对象放回；不能覆盖后来出现的目录。
pub(super) fn move_named(src: (&File, &OsStr), dst: (&File, &OsStr), (expected, path): (&File, &Path)) -> io::Result<()> {
    let current = user_dir::open_existing_child(src.0, Path::new(src.1)).map_err(|err| binding::inaccessible("migration", path, err))?;
    if !binding::same(&current, expected)? {
        return Err(binding::changed("migration", path));
    }
    renameat_with(src.0, src.1, dst.0, dst.1, RenameFlags::NOREPLACE)?;
    let moved = user_dir::open_existing_child(dst.0, Path::new(dst.1));
    // 改名后重开实际落地的目录；路径检查与改名之间仍可能发生替换。
    if !moved.and_then(|file| binding::same(&file, expected)).unwrap_or(false) {
        let _ = renameat_with(dst.0, dst.1, src.0, src.1, RenameFlags::NOREPLACE);
        return Err(binding::changed("migration", path));
    }
    // 源与目标可以位于不同的父目录，只有两边同步之后才交付。
    dst.0.sync_all()?;
    src.0.sync_all()
}

/// 备份名称始终留在已打开的原卷目录，不覆盖已有备份。
pub(super) struct Archive<'a> {
    pub(super) path: &'a Path,
    pub(super) source: &'a File,
    pub(super) parent: &'a File,
    pub(super) workspace: &'a File,
    pub(super) fixed: bool,
}

impl Archive<'_> {
    pub(super) fn store(&self, id: &str) -> io::Result<()> {
        let base = self.path.file_name().ok_or_else(|| io::Error::other("备份目录名无效"))?;
        if self.fixed { self.store_fixed(id, base) } else { self.store_tree(id, base) }
    }

    fn store_tree(&self, id: &str, base: &OsStr) -> io::Result<()> {
        for attempt in 0.. {
            let backup = backup_name(id, attempt, base);
            match move_named((self.parent, base), (self.workspace, &backup), (self.source, self.path)) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                result => return result,
            }
        }
        unreachable!()
    }

    // 固定控制目录和日志仍可被其他读取者持有，归档只转移业务条目。
    fn store_fixed(&self, id: &str, base: &OsStr) -> io::Result<()> {
        for attempt in 0.. {
            let backup = backup_name(id, attempt, base);
            match mkdirat(self.workspace, &backup, Mode::RWXU) {
                Err(Errno::EXIST) => continue,
                result => result?,
            }
            return self.move_fixed_entries(id, &backup);
        }
        unreachable!()
    }

    fn move_fixed_entries(&self, id: &str, backup: &OsStr) -> io::Result<()> {
        self.workspace.sync_all()?;
        let stamp = marker_name(id);
        let skip = [OsStr::new(user_dir::LOGS), OsStr::new(METADATA), OsStr::new(INDEX), OsStr::new(&stamp)];
        let target = user_dir::open_existing_child(self.workspace, Path::new(backup))?;
        move_entries(self.source, &target, &skip)?;
        clear_marker(self.source, id)
    }
}

fn backup_name(id: &str, attempt: i32, base: &OsStr) -> OsString {
    let mut backup = OsString::from(format!(".ssmt4-backup-{id}-{attempt}-"));
    backup.push(base);
    backup
}
