//! 迁移标记授权接管本轮的副本，不能把用户内容当成事务残留。
//! 固定目录的父目录不可改名，只归档其他目录项。

use super::{super::descriptor, INDEX, METADATA, transfer, user_dir};
use rustix::{
    fs::{CWD, Mode, OFlags, RenameFlags, ResolveFlags, mkdirat, openat2, renameat_with},
    io::Errno,
};
use std::{
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read},
    path::{Path, PathBuf},
};

pub(super) fn marker_name(id: &str) -> String {
    format!(".ssmt4-transfer-{id}")
}

/// 只有自有普通标记能授权整理目录；读盘故障不是“没有标记”。
pub(super) fn marker(path: &Path, id: &str) -> io::Result<bool> {
    // 固定 inode 后才检查类型和读取，不激活设备，也不会阻塞在 FIFO 上。
    let found = openat2(
        CWD,
        path.join(marker_name(id)),
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::NO_SYMLINKS,
    );
    let file = match found {
        Err(Errno::NOENT) => return Ok(false),
        result => File::from(result?),
    };
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.len() != id.len() as u64 {
        return Ok(false);
    }
    let reader = File::open(descriptor(&file))?;
    let mut bytes = Vec::with_capacity(id.len());
    reader.take(id.len() as u64 + 1).read_to_end(&mut bytes)?;
    Ok(bytes == id.as_bytes())
}

pub(super) fn clear_marker(target: &Path, id: &str) -> io::Result<()> {
    // 只清理本次事务写入的标记，其他同名内容继续保留。
    if marker(target, id)? {
        fs::remove_file(target.join(marker_name(id)))?;
    }
    Ok(())
}

pub(super) fn move_entries(source: &File, target: &File, skip: &[&OsStr]) -> io::Result<()> {
    // 先读完目录项，再开始改名，避免改变尚未读取的目录游标。
    let names = fs::read_dir(descriptor(source))?.map(|entry| entry.map(|entry| entry.file_name())).collect::<io::Result<Vec<_>>>()?;
    for name in names {
        if skip.contains(&name.as_os_str()) {
            continue;
        }
        renameat_with(source, &name, target, &name, RenameFlags::NOREPLACE)?;
    }
    target.sync_all()?;
    source.sync_all()
}

/// rename 返回后同步父目录，等待发布名称持久化才更新索引。
fn sync_parent(path: &Path) -> io::Result<()> {
    let parent = path.parent().ok_or_else(|| io::Error::other("目录缺少父路径"))?;
    user_dir::open_existing(parent)?.sync_all()
}

pub(super) fn sync_renamed(source: &Path, target: &Path) -> io::Result<()> {
    sync_parent(target)?;
    if source.parent() != target.parent() {
        sync_parent(source)?;
    }
    Ok(())
}

/// 默认根及基目录直属目标使用固定控制目录，不在基目录创建同级暂存或备份。
pub(super) fn workspace<'a>(path: &'a Path, locations: &'a Path) -> io::Result<&'a Path> {
    let parent = path.parent().ok_or_else(|| io::Error::other("目录缺少父路径"))?;
    if Some(parent) == locations.parent().and_then(Path::parent) { Ok(locations) } else { Ok(parent) }
}

/// 先抢占备份名；现有备份永远不被覆盖。
fn reserve_backup((path, parent): (&Path, &Path), id: &str, fixed_root: bool) -> io::Result<PathBuf> {
    let base = path.file_name().ok_or_else(|| io::Error::other("备份目录名无效"))?;
    let mut attempt = 0;
    // 重试只更换末尾序号，备份始终留在调用方选定的原卷目录中。
    loop {
        let mut name = OsString::from(format!(".ssmt4-backup-{id}-{attempt}-"));
        name.push(base);
        let backup = parent.join(name);
        let result =
            if fixed_root { mkdirat(CWD, &backup, Mode::RWXU) } else { renameat_with(CWD, path, CWD, &backup, RenameFlags::NOREPLACE) };
        match result {
            Err(Errno::EXIST) => attempt += 1,
            result => {
                result?;
                return Ok(backup);
            }
        }
    }
}

/// 固定目录及其 inode 保持原位，只把其他已停用的目录项移入原卷备份。
fn archive_fixed(path: &Path, backup: &Path, id: &str) -> io::Result<()> {
    let source = user_dir::open_existing(path)?;
    let stamp = marker_name(id);
    let keep_stamp = marker(path, id)?;
    let skip = [OsStr::new(user_dir::LOGS), OsStr::new(METADATA), OsStr::new(INDEX), OsStr::new(&stamp)];
    let target = user_dir::open_existing(backup)?;
    move_entries(&source, &target, &skip[..3 + usize::from(keep_stamp)])?;
    if keep_stamp {
        // 清除自有标记前先同步所有已移走的文件，避免中断后失去可重试状态。
        clear_marker(path, id)?;
        source.sync_all()?;
    }
    Ok(())
}

/// 每个备份保留在原卷，连续中断同一计划也不覆盖上一次的旧副本。
pub(super) fn archive(path: &Path, id: &str, locations: &Path) -> io::Result<()> {
    let fixed_root = Some(path) == locations.parent();
    if fixed_root {
        transfer::check_fixed_metadata(&path.join(METADATA))?;
    }
    let backup = reserve_backup((path, workspace(path, locations)?), id, fixed_root)?;
    if fixed_root {
        // 只有备份目录项持久化后，才能把文件移出固定目录的父目录。
        sync_parent(&backup)?;
        archive_fixed(path, &backup, id)
    } else {
        sync_renamed(path, &backup)
    }
}
