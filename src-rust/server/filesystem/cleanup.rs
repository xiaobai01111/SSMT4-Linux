//! 只有调用者已经取得业务所有权的目录才允许清空，递归绝不越过挂载边界。

use rustix::fs::{AtFlags, Dir, Mode, OFlags, ResolveFlags, openat2, statat, unlinkat};
use rustix::io::Errno;
use std::{fs::File, io, os::unix::fs::MetadataExt};

/// 删除前以父目录为锚复核身份；目录不再为空时 rmdir 自身也会拒绝删除。
pub(crate) fn remove_held_dir(parent: &File, name: impl rustix::path::Arg + Copy, held: &File) -> io::Result<()> {
    let stat = statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let meta = held.metadata()?;
    if (stat.st_dev, stat.st_ino) != (meta.dev(), meta.ino()) {
        return Err(io::Error::other("待清理目录已被替换"));
    }
    Ok(unlinkat(parent, name, AtFlags::REMOVEDIR)?)
}

/// 从固定 FD 枚举。链接只删条目，子目录不可跨挂载，即使是同一设备的 bind mount。
pub(crate) fn clear_directory(directory: &File) -> io::Result<()> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    // 调用者证明的是目录句柄而非展示路径；
    // 即使上层目录被移动也从同一对象继续枚举。
    for item in Dir::read_from(directory)? {
        let item = item?;
        let name = item.file_name();
        if matches!(name.to_bytes(), b"." | b"..") {
            continue;
        }
        // 让内核确认当前条目类型，不能用可能过期的枚举结果授权递归。
        match unlinkat(directory, name, AtFlags::empty()) {
            Ok(()) => continue,
            Err(Errno::ISDIR) => (),
            Err(error) => return Err(error.into()),
        }
        let child = File::from(openat2(directory, name, flags, Mode::empty(), ResolveFlags::NO_XDEV)?);
        clear_directory(&child)?;
        remove_held_dir(directory, name, &child)?;
    }
    directory.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    // 链接自身应被解除，但独立目录中的哨兵不能被遍历或写入。
    #[test]
    fn clearing_a_staged_tree_unlinks_links_without_touching_their_targets() -> io::Result<()> {
        let cache = tempfile::tempdir()?;
        let outside = tempfile::tempdir()?;
        fs::create_dir(cache.path().join("nested"))?;
        let sentinel = outside.path().join("keep");
        let write_sentinel = fs::write(&sentinel, b"outside");
        write_sentinel.map_err(|e| io::Error::new(e.kind(), format!("创建外部哨兵：{e}")))?;
        symlink(outside.path(), cache.path().join("nested/foreign"))?;
        let staged = File::open(cache.path())?;
        clear_directory(&staged)?;
        assert_eq!(fs::read_dir(cache.path())?.count(), 0);
        let retained = fs::read(sentinel)?;
        assert_eq!(retained, b"outside");
        Ok(())
    }

    // 保留被移走的目录 FD，确保一个同名空目录也不能继承它的删除授权。
    #[test]
    fn refuses_to_remove_an_empty_replacement_with_an_old_handle() -> io::Result<()> {
        let cache = tempfile::tempdir()?;
        let parent = File::open(cache.path())?;
        let path = cache.path().join("stage");
        fs::create_dir(&path)?;
        let previous = File::open(&path)?;
        let detached = fs::rename(&path, cache.path().join("moved"));
        detached.map_err(|e| io::Error::new(e.kind(), format!("移走原暂存目录：{e}")))?;
        fs::create_dir(&path)?;
        assert!(remove_held_dir(&parent, "stage", &previous).is_err());
        assert!(path.is_dir());
        Ok(())
    }
}
