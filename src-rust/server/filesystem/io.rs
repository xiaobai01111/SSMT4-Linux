//! 读操作先固定普通文件的 inode。写操作在同一个父目录里暂存、同步和发布。

use super::{Root, descriptor};
use rustix::fs::{AtFlags, FileType, OFlags, statat};
use rustix::io::Errno;
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
};
use tempfile::{Builder, NamedTempFile};

/// 先检查文件类型，再申请读权限；中间的路径替换不会改变返回的内容来源。
pub(super) fn read_bytes(root: &Root, target: &Path) -> io::Result<Vec<u8>> {
    let pinned = root.open_relative(root.relative(target)?, OFlags::PATH)?;
    if !pinned.metadata()?.is_file() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "读取目标必须是普通文件"));
    }
    // O_PATH 不会激活设备或阻塞在管道上。通过已验证的句柄重开，避免再次解析用户路径。
    let mut reader = File::open(descriptor(&pinned))?;
    let mut bytes = Vec::new();
    reader.read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// 保留原始结尾，只把一个明确给出的普通文件名提交给发布步骤。
fn leaf_name<'a>(relative: &'a Path, target: &Path) -> io::Result<&'a OsStr> {
    let last = target.as_os_str().as_bytes().rsplit(|&byte| byte == b'/').next();
    // Path::file_name 会略去末尾的 / 和 /.；写入不能擅自把目录请求变成文件覆盖。
    relative
        .file_name()
        .filter(|name| Some(name.as_bytes()) == last)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "写入目标缺少普通文件名"))
}

/// 持有父目录到发布结束，外部替换中间链接不会重定向暂存或重命名。
pub(super) fn destination<'a>(root: &Root, target: &'a Path) -> io::Result<(File, &'a OsStr)> {
    let relative = root.relative(target)?;
    let name = leaf_name(relative, target)?;
    // 单组件文件名的父目录用点表示，避免向内核传递空路径。
    let parent = relative.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    Ok((root.open_relative(parent, OFlags::RDONLY | OFlags::DIRECTORY)?, name))
}

/// 仅已存在的普通文件可以替换；悬空链接和特殊文件不视为首次创建。
fn existing(parent: &File, name: &OsStr) -> io::Result<bool> {
    match statat(parent, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(stat) if FileType::from_raw_mode(stat.st_mode) == FileType::RegularFile => Ok(true),
        Ok(_) => Err(io::Error::new(io::ErrorKind::InvalidInput, "拒绝覆盖链接或特殊文件")),
        Err(Errno::NOENT) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

/// 仅回收本次独占创建的暂存文件；清理也失败时保留两项原因。
fn discard(stage: NamedTempFile, failure: io::Error) -> io::Error {
    let cleanup = stage.close();
    match cleanup {
        Ok(()) => failure,
        Err(error) => io::Error::new(failure.kind(), format!("{failure}；清理暂存文件失败：{error}")),
    }
}

/// 首次创建使用无覆盖发布。并发创建的条目不会在检查与发布之间被覆盖。
fn publish(stage: NamedTempFile, destination: &Path, replace: bool) -> io::Result<()> {
    let published = if replace { stage.persist(destination) } else { stage.persist_noclobber(destination) };
    published.map(|_| ()).map_err(|failure| discard(failure.file, failure.error))
}

/// 写入与同步全部成功后才移交文件名；错误保留系统报告的权限、空间等类别。
fn replace_with(root: &Root, target: &Path, write_body: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let (parent, name) = destination(root, target)?;
    write_at(&parent, name, write_body)
}

/// 父目录由调用方逐级打开并持有，可与资源目录锁共用同一个锚点。
pub(crate) fn write_at(parent: &File, name: &OsStr, write_body: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    write_at_mode((parent, name), existing(parent, name)?, write_body)
}

// 独立事务首次登记时，同号的现有文件必须原样保留。
pub(crate) fn write_new_at(parent: &File, name: &OsStr, write_body: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    write_at_mode((parent, name), false, write_body)
}

// 批量日志先同步所有暂存正文，再发布名称；崩溃不能用未写完的文件覆盖旧阶段。
pub(crate) fn stage_metadata(parent: &File, bytes: &[u8]) -> io::Result<NamedTempFile> {
    let mut stage = Builder::new().prefix(".ssmt4-").tempfile_in(descriptor(parent))?;
    match stage.write_all(bytes) {
        Ok(()) => Ok(stage),
        Err(error) => Err(discard(stage, error)),
    }
}

pub(crate) fn publish_metadata((parent, name): (&File, &OsStr), stage: NamedTempFile, initial: bool) -> io::Result<()> {
    publish(stage, &descriptor(parent).join(name), !initial && existing(parent, name)?)
}

fn write_at_mode((parent, name): (&File, &OsStr), replace: bool, write_body: impl FnOnce(&mut File) -> io::Result<()>) -> io::Result<()> {
    let directory = descriptor(parent);
    // 临时文件名由 tempfile 在指定目录独占创建，权限默认为 0600。
    let mut stage = Builder::new().prefix(".ssmt4-").tempfile_in(&directory)?;
    let written = write_body(stage.as_file_mut()).and_then(|()| stage.as_file().sync_all());
    if let Err(error) = written {
        return Err(discard(stage, error));
    }
    publish(stage, &directory.join(name), replace)?;
    // 发布是提交点；此后的同步错误表示持久性未知，不能假称原文件仍在。
    parent.sync_all().map_err(|e| io::Error::new(e.kind(), format!("文件已发布，父目录同步失败：{e}")))
}

pub(super) fn write_bytes(root: &Root, target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_with(root, target, |file| file.write_all(bytes))
}

#[cfg(test)]
mod tests {
    use super::super::temp_root;
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
        thread,
    };

    /// 保留旧文件的打开句柄来验证 rename 的替换语义及文件创建权限。
    #[test]
    fn publishes_private_files_and_keeps_the_previous_open_inode() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let path = Path::new("data");
        root.atomic_write(path, b"first")?;
        let mut old = File::open(temp.path().join(path))?;
        // 二进制数据包含非法 UTF-8，读取接口必须逐字节返回。
        root.atomic_write(path, &[0xff, 0])?;
        assert_eq!(root.safe_read(path)?, [0xff, 0]);
        let mut first = String::new();
        old.read_to_string(&mut first)?;
        assert_eq!(first, "first");
        // umask 可以进一步收紧所有者权限，但不能给其他用户任何权限。
        assert_eq!(old.metadata()?.permissions().mode() & 0o077, 0);
        Ok(())
    }

    /// 写到一半发生 ENOSPC 必须丢弃本次暂存，且不能清理同目录中的其他文件。
    #[test]
    fn partial_write_preserves_original_and_cleans_only_its_stage() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let path = Path::new("data");
        root.atomic_write(path, b"original")?;
        root.atomic_write(Path::new(".ssmt4-unrelated"), b"other")?;
        let failed = replace_with(&root, path, |file| {
            file.write_all(b"partial")?;
            Err(Errno::NOSPC.into())
        });
        assert_eq!(failed.unwrap_err().raw_os_error(), Some(Errno::NOSPC.raw_os_error()));
        assert_eq!(root.safe_read(path)?, b"original");
        assert_eq!(fs::read_dir(temp.path())?.count(), 2);
        Ok(())
    }

    /// 在写入回调中插入竞争者，确定性地重现两个进程争抢同一个新文件名。
    #[test]
    fn concurrent_creation_keeps_the_winning_file() -> io::Result<()> {
        let (_temp, root) = temp_root()?;
        let path = Path::new("new");
        let failed = replace_with(&root, path, |file| {
            root.atomic_write(path, b"winner")?;
            file.write_all(b"too late")
        });
        assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(root.safe_read(path)?, b"winner");
        Ok(())
    }

    /// 打开根后将其原名换成外部链接，随后的读写仍然作用于原目录。
    #[test]
    fn root_name_replacement_cannot_redirect_an_open_handle() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let name = temp.path().join("root");
        fs::create_dir(&name)?;
        let root = Root::open_dir(&name)?;
        let original = temp.path().join("moved");
        let moved = fs::rename(&name, &original);
        moved?;
        symlink(temp.path(), &name)?;
        root.atomic_write(Path::new("private"), b"inside")?;
        assert_eq!(root.safe_read(Path::new("private"))?, b"inside");
        assert!(original.join("private").is_file());
        assert!(!temp.path().join("private").try_exists()?);
        Ok(())
    }

    /// 父目录链接和末级链接都不能改写外部文件，缺失目标保留 NotFound。
    #[test]
    fn rejects_redirects_special_files_and_bad_write_names() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let outside = tempfile::tempdir()?;
        let other = NamedTempFile::new_in(outside.path())?;
        symlink(other.path(), temp.path().join("link"))?;
        symlink(outside.path(), temp.path().join("parent"))?;
        for name in ["link", "parent/new", "../outside", "file/", "file/.", "."] {
            assert!(root.atomic_write(Path::new(name), b"wrong").is_err(), "{name}");
        }
        assert_eq!(other.as_file().metadata()?.len(), 0);
        assert!(root.safe_read(Path::new("link")).is_err());
        assert!(root.safe_read(Path::new(".")).is_err());
        assert_eq!(root.safe_read(Path::new("absent")).unwrap_err().kind(), io::ErrorKind::NotFound);
        Ok(())
    }

    /// 读者和发布者没有共用互斥锁，每次读取都必须得到某一份完整内容。
    fn check_snapshots(root: &Root, path: &Path, choices: &[&[u8]]) -> io::Result<()> {
        for _ in 0..24 {
            let bytes = root.safe_read(path)?;
            assert!(choices.contains(&bytes.as_slice()));
        }
        Ok(())
    }

    /// 两个写者各自持有暂存文件，最后一个成功发布的写者决定最终内容。
    #[test]
    fn concurrent_replacements_never_publish_a_partial_payload() -> io::Result<()> {
        let (_temp, root) = temp_root()?;
        let path = Path::new("shared");
        let one = vec![1; 16384];
        let two = vec![2; 16384];
        root.atomic_write(path, &one)?;
        let write = |bytes: &[u8]| (0..12).try_for_each(|_| root.atomic_write(path, bytes));
        thread::scope(|threads| -> io::Result<()> {
            let first = threads.spawn(|| write(&one));
            let second = threads.spawn(|| write(&two));
            check_snapshots(&root, path, &[&one, &two])?;
            first.join().unwrap()?;
            second.join().unwrap()
        })
    }
}
