//! 相对链接通常由 openat2 直接解析。绝对链接只有在同一根内重新定位后才能使用。

use super::{Root, descriptor};
use rustix::fs::{OFlags, PROC_SUPER_MAGIC, ResolveFlags, fstatfs, readlinkat};
use rustix::io::Errno;
use std::{
    collections::VecDeque,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

// 固定链接本身时不触发目标文件的打开或设备驱动的副作用。
const ENTRY: OFlags = OFlags::PATH.union(OFlags::NOFOLLOW);

/// 空名字让 readlinkat 从同一个 O_PATH 句柄读取链接，而非再次打开目录项。
fn link_text(file: &File) -> io::Result<PathBuf> {
    let bytes = readlinkat(file, "", Vec::new())?.into_bytes();
    Ok(OsString::from_vec(bytes).into())
}

/// 缺失条目由打开操作报告；只有存在且非链接的条目返回 None。
pub(super) fn inspect(root: &Root, target: &Path) -> io::Result<Option<PathBuf>> {
    let entry = root.open_relative(root.relative(target)?, ENTRY)?;
    if entry.metadata()?.is_symlink() {
        return link_text(&entry).map(Some);
    }
    Ok(None)
}

pub(super) fn resolved(root: &Root, target: &Path) -> io::Result<PathBuf> {
    let entry = root.open_relative(root.relative(target)?, OFlags::PATH)?;
    // procfs 报告打开对象的实际名称；调用者不能用这个瞬时名称授权后续写入。
    let actual = fs::read_link(descriptor(&entry))?;
    let anchor = fs::read_link(descriptor(&root.directory))?;
    if !actual.starts_with(anchor) {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "解析期间目标已移出根目录"));
    }
    Ok(actual)
}

struct Walk {
    // 已展开前缀始终为相对路径，空前缀代表根句柄本身。
    prefix: PathBuf,
    // 尚未访问的原始名称。遇到链接时把它的目标插入队首。
    pending: VecDeque<OsString>,
    links: u8,
}

impl Walk {
    /// 路径末尾的斜杠也要求前一组件为目录；保留点和上级分量直到实际遍历。
    fn prepend(&mut self, path: &Path) {
        let bytes = path.as_os_str().as_bytes();
        if bytes.ends_with(b"/") {
            self.pending.push_front(".".into());
        }
        for name in bytes.rsplit(|&byte| byte == b'/').filter(|name| !name.is_empty()) {
            self.pending.push_front(OsStr::from_bytes(name).to_owned());
        }
    }

    fn follow(&mut self, root: &Root, link: &File) -> io::Result<()> {
        // 与 Linux 一样最多展开 40 次，连续不同的链接和真正的环都受此限制。
        self.links += 1;
        // procfs 魔术链接可以直接指代内核对象，不能将其文本当作普通路径重新打开。
        if self.links > 40 || fstatfs(link)?.f_type == PROC_SUPER_MAGIC {
            return Err(Errno::LOOP.into());
        }
        let target = link_text(link)?;
        if target.is_absolute() {
            // 绝对目标重新检查根前缀；相对目标保留链接所在的父目录。
            self.prefix.clear();
        }
        self.prepend(root.relative(&target)?);
        Ok(())
    }

    fn entry(&mut self, root: &Root, name: &OsStr, flags: OFlags) -> io::Result<()> {
        let path = self.prefix.join(name);
        // 前缀若被并发换成链接，NO_SYMLINKS 使本次操作失败；末级链接可被固定并读取。
        let file = root.open_checked(&path, ENTRY, ResolveFlags::NO_SYMLINKS)?;
        let metadata = file.metadata()?;
        let last = self.pending.is_empty();
        // 检查链接原文时只有末级保留 NOFOLLOW；路径中的其他链接仍须展开。
        if metadata.is_symlink() && !(last && flags.contains(OFlags::NOFOLLOW)) {
            return self.follow(root, &file);
        }
        if !last && !metadata.is_dir() {
            return Err(Errno::NOTDIR.into());
        }
        self.prefix = path;
        Ok(())
    }

    fn step(&mut self, root: &Root, name: &OsStr, flags: OFlags) -> io::Result<()> {
        // 上一步已确认后续组件的父节点是目录，才能应用点和上级组件。
        match name.as_bytes() {
            b"." => Ok(()),
            b".." if self.prefix.pop() => Ok(()),
            b".." => Err(io::Error::new(io::ErrorKind::PermissionDenied, "链接越出指定根目录")),
            _ => self.entry(root, name, flags),
        }
    }
}

/// BENEATH 拒绝所有绝对跳转；从根句柄逐项处理后，最终打开仍由内核执行边界检查。
pub(super) fn rebase(root: &Root, relative: &Path, flags: OFlags) -> io::Result<File> {
    let mut walk = Walk { prefix: PathBuf::new(), pending: VecDeque::new(), links: 0 };
    walk.prepend(relative);
    while let Some(name) = walk.pending.pop_front() {
        walk.step(root, &name, flags)?;
    }
    let target = Path::new(".").join(walk.prefix);
    // 并发替换不能在最后一次打开时引入未经检查的新链接。
    root.open_checked(&target, flags, ResolveFlags::NO_SYMLINKS)
}

#[cfg(test)]
mod tests {
    use super::super::temp_root;
    use super::*;
    use std::os::unix::fs::symlink;

    /// 绝对目标仍在根内时，可继续解析后续相对分量；读取和路径展示指向同一文件。
    #[test]
    fn reads_raw_links_and_resolves_mixed_absolute_and_relative_chains() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let sub = temp.path().join("sub");
        fs::create_dir(&sub)?;
        let file = Path::new("sub/data");
        root.atomic_write(file, b"contents")?;
        symlink("data", temp.path().join("sub/relative"))?;
        symlink(&sub, temp.path().join("absolute"))?;
        let chain = Path::new("absolute/relative");
        assert_eq!(root.inspect_symlink(chain)?, Some("data".into()));
        assert_eq!(root.inspect_symlink(file)?, None);
        assert_eq!(root.resolve_symlink(chain)?, temp.path().join(file));
        assert_eq!(root.safe_read(chain)?, b"contents");
        // 在普通文件后追加斜杠要求目录，即使原始输入和中间链接都是绝对路径。
        let as_dir = temp.path().join("absolute/relative/.");
        assert_eq!(root.resolve_symlink(&as_dir).unwrap_err().kind(), io::ErrorKind::NotADirectory);
        root.atomic_write(Path::new("absolute/second"), b"two")?;
        assert_eq!(root.safe_read(Path::new("sub/second"))?, b"two");
        Ok(())
    }

    #[test]
    fn distinguishes_dangling_links_loops_and_component_escapes() -> io::Result<()> {
        let (temp, root) = temp_root()?;
        let dangling = Path::new("dangling");
        symlink("missing", temp.path().join(dangling))?;
        assert_eq!(root.inspect_symlink(dangling)?, Some("missing".into()));
        assert_eq!(root.resolve_symlink(dangling).unwrap_err().kind(), io::ErrorKind::NotFound);
        symlink(temp.path().join("b"), temp.path().join("a"))?;
        symlink("a", temp.path().join("b"))?;
        assert_eq!(root.resolve_symlink(Path::new("a")).unwrap_err().raw_os_error(), Some(Errno::LOOP.raw_os_error()));
        // 即使外部目标并不存在也必须报告越界，不能将其误报为悬空。
        symlink(temp.path().with_added_extension("outside"), temp.path().join("escape"))?;
        assert_eq!(root.resolve_symlink(Path::new("escape")).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        Ok(())
    }
}
