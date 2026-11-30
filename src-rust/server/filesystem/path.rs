//! 保留两种语义：词法路径用于展示，实际访问保留链接和上级组件的内核解析顺序。

use super::{ResolvedPath, Root};
use rustix::fs::{CWD, Mode, OFlags, ResolveFlags, openat2};
use rustix::io::Errno;
use std::{
    ffi::OsStr,
    fs::File,
    io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

fn outside() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "路径越出指定根目录")
}

/// 旧内核没有等价保证。其他错误（包括并发重命名时的 EAGAIN）原样传递。
fn open_error(error: Errno) -> io::Error {
    match error {
        Errno::NOSYS => io::Error::new(io::ErrorKind::Unsupported, "当前内核不支持 openat2"),
        _ => error.into(),
    }
}

pub(super) fn root(root: &Path) -> io::Result<Root> {
    // 相对根会依赖进程工作目录，带上级组件的根也没有稳定的展示前缀。
    if !root.is_absolute() || root.components().any(|part| part == Component::ParentDir) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "根目录必须是无上级组件的绝对路径"));
    }
    // 一次系统调用打开锚点；即使随后该名字被替换，所有受限操作仍从这个句柄出发。
    let flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let fd = openat2(CWD, root, flags, Mode::empty(), ResolveFlags::NO_SYMLINKS).map_err(open_error)?;
    Ok(Root { directory: fd.into(), path: root.components().collect() })
}

impl Root {
    /// 绝对输入按路径组件剥离根前缀；相对输入直接以此根为起点。
    pub(super) fn relative<'a>(&self, target: &'a Path) -> io::Result<&'a Path> {
        if target.as_os_str().is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "目标路径为空"));
        }
        if !target.is_absolute() {
            return Ok(target);
        }
        let tail = target.strip_prefix(&self.path).map_err(|_| outside())?;
        // 根本身也可以查询，Linux 需要显式的点来打开当前目录。
        if tail.as_os_str().is_empty() {
            return Ok(Path::new("."));
        }
        // strip_prefix 按组件比较时会修剪末尾的 / 和 /.。从同一输入切片取回原始结尾。
        let bytes = target.as_os_str().as_bytes();
        let range = bytes.subslice_range(tail.as_os_str().as_bytes()).ok_or_else(outside)?;
        Ok(Path::new(OsStr::from_bytes(&bytes[range.start..])))
    }

    /// relative 保留原始 ..，不允许先将 link/.. 折叠再交给内核。
    pub(super) fn open_relative(&self, relative: &Path, flags: OFlags) -> io::Result<File> {
        match self.open_checked(relative, flags, ResolveFlags::empty()) {
            Err(e) if e.raw_os_error() == Some(Errno::XDEV.raw_os_error()) => super::symlink::rebase(self, relative, flags),
            result => result,
        }
    }

    /// 绝对链接的逐项展开可以进一步禁止中间链接，不能放宽根目录约束。
    pub(super) fn open_checked(&self, relative: &Path, flags: OFlags, extra: ResolveFlags) -> io::Result<File> {
        // 禁止 procfs 魔术链接取得另一棵目录树中的文件描述符。
        let resolve = ResolveFlags::BENEATH | ResolveFlags::NO_MAGICLINKS | extra;
        let attempt = || openat2(&self.directory, relative, flags | OFlags::CLOEXEC, Mode::empty(), resolve);
        // 内核在并发重命名期间可能无法证明 .. 安全。有限重试仍使用完全相同的约束。
        for _ in 0..8 {
            match attempt() {
                Err(Errno::AGAIN) => std::thread::yield_now(),
                result => return result.map(File::from).map_err(open_error),
            }
        }
        Err(Errno::AGAIN.into())
    }
}

/// 只维护相对分量栈；即使稍后能重新进入根，越过根的那一步也应报错。
fn lexical(relative: &Path) -> io::Result<PathBuf> {
    let mut tail = PathBuf::new();
    for part in relative.components() {
        match part {
            Component::Normal(name) => tail.push(name),
            Component::ParentDir if !tail.pop() => return Err(outside()),
            Component::CurDir | Component::ParentDir => (),
            _ => return Err(outside()),
        }
    }
    Ok(tail)
}

pub(super) fn resolve(root: &Root, target: &Path) -> io::Result<ResolvedPath> {
    let relative = root.relative(target)?;
    let lexical = root.path.join(lexical(relative)?);
    // ENOENT 表示实际目标或某个祖先缺失；无权限、循环和越界不可误报为缺失。
    let exists = match root.open_relative(relative, OFlags::PATH) {
        Ok(_) => true,
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error),
    };
    Ok(ResolvedPath { lexical, exists })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    /// 词法展示可以相同，实际解析结果仍取决于符号链接所指的目录。
    #[test]
    fn separates_lexical_normalization_from_physical_resolution() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = Root::open_dir(dir.path())?;
        fs::create_dir_all(dir.path().join("inner/deep"))?;
        symlink("inner/deep", dir.path().join("link"))?;
        // link/.. 指向 inner，纯词法化则把二者一起消去。
        let actual = tempfile::NamedTempFile::new_in(dir.path().join("inner"))?;
        let name = Path::new(actual.path().file_name().unwrap());
        let through_link = Path::new("./link/..").join(name);
        let resolved = root.resolve_path(&through_link)?;
        assert!(resolved.exists);
        assert_eq!(resolved.lexical, dir.path().join(name));
        assert!(!root.resolve_path(&resolved.lexical)?.exists);
        assert_eq!(root.resolve_path(&dir.path().join(&through_link))?, resolved);
        assert!(root.resolve_path(dir.path())?.exists);
        Ok(())
    }

    /// 同名开头的兄弟目录不能通过边界检查，空目标也不能被视作根目录。
    #[test]
    fn rejects_component_escapes_prefix_collisions_and_invalid_roots() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let root = Root::open_dir(dir.path())?;
        let sibling = dir.path().with_added_extension("other");
        for target in [sibling.as_path(), Path::new("../outside"), Path::new("a/../../x"), Path::new("")] {
            assert!(root.resolve_path(target).is_err());
        }
        // 路径出现链接时也由内核检查，链接指向父目录不能借此逃逸。
        symlink("..", dir.path().join("escape"))?;
        assert!(root.resolve_path(Path::new("escape")).is_err());
        assert!(Root::open_dir(Path::new(".")).is_err());
        assert!(Root::open_dir(&dir.path().join("escape")).is_err());
        Ok(())
    }
}
