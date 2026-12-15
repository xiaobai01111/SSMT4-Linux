//! 证明记录内核身份与正文，清理不读取任务回执或跟随资源链接。

use crate::{
    checksum,
    server::filesystem::{FileMark, descriptor},
};
use rustix::fs::{AtFlags, Dir, Mode, OFlags, ResolveFlags, StatxFlags, openat2, readlinkat, statx};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
};

// 不跨挂载、不解析链接；允许固定链接自身以核对其正文。
const LOCAL: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_XDEV).union(ResolveFlags::NO_SYMLINKS);

// 出生时间和设备号一起区分同名替代对象，不用会随部署变化的 ctime。
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Identity(u64, u64, i64, u32);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub(super) struct Node {
    pub(super) id: Identity,
    // 节点类型随稳定身份入证，普通文件和链接不能互相替换。
    pub(super) kind: Kind,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
pub(super) enum Kind {
    Directory,
    Regular([u8; 32]),
    Link(Vec<u8>),
}

// 清单的键序也是隔离叶号；保持排序才能在进程重启后找到同一节点。
pub(super) type Inventory = BTreeMap<String, Node>;
pub(super) type Marks = BTreeMap<String, FileMark>;

pub(super) fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "3DMigoto 部署内容或归属证明不匹配")
}

pub(super) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    // 非缺失错误代表无法确认，不应当作已清理或空槽。
    match result {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

pub(super) fn identity(file: &File) -> io::Result<Identity> {
    let m = file.metadata()?;
    // 出生时间不随布局或清理变化，拒绝把复用的 inode 编号误认作旧目录。
    let birth = statx(file, "", AtFlags::EMPTY_PATH, StatxFlags::BTIME)?;
    if birth.stx_mask & StatxFlags::BTIME.bits() == 0 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, "文件系统不提供 3DMigoto 归属所需的创建时间"));
    }
    Ok(Identity(m.dev(), m.ino(), birth.stx_btime.tv_sec, birth.stx_btime.tv_nsec))
}

pub(super) fn pinned(parent: &File, path: &str) -> io::Result<File> {
    // O_PATH 固定链接叶自身，不用打开外部 Mod 或下载缓存。
    Ok(openat2(parent, path, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty(), LOCAL)?.into())
}

pub(super) fn directory(parent: &File, path: &str) -> io::Result<File> {
    // 只有预期为真实目录的路径才能取得可枚举的句柄。
    Ok(openat2(parent, path, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC, Mode::empty(), LOCAL)?.into())
}

pub(super) fn names(directory: &File) -> io::Result<Vec<String>> {
    let mut names = Vec::new();
    for entry in Dir::read_from(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        if name.to_bytes() == b"." || name.to_bytes() == b".." {
            continue;
        }
        // 无法无损写入清单的目录名不能仅在清理阶段跳过。
        names.push(name.to_str().map_err(|_| conflict())?.to_owned());
    }
    Ok(names)
}

fn regular(file: &File, sync: bool) -> io::Result<Kind> {
    let opened = File::open(descriptor(file))?;
    let mut hash = Sha256::new();
    // 只有已固定为普通文件的 FD 才能读取；哈希期间不重新解析原名称。
    checksum::update(&opened, &mut hash)?;
    if sync {
        opened.sync_all()?;
    }
    Ok(Kind::Regular(hash.finalize().into()))
}

pub(super) fn observe(file: &File, sync: bool) -> io::Result<(Node, FileMark)> {
    let before = FileMark::capture(file)?;
    let meta = file.metadata()?;
    let kind = node_kind(file, &meta, sync)?;
    let id = identity(file)?;
    // 检查既覆盖树的属主，也覆盖读取期间普通文件或链接被改写的情况。
    if meta.uid() != rustix::process::geteuid().as_raw() || before != FileMark::capture(file)? {
        return Err(conflict());
    }
    Ok((Node { id, kind }, before))
}

fn node_kind(file: &File, meta: &Metadata, sync: bool) -> io::Result<Kind> {
    if meta.is_dir() {
        return Ok(Kind::Directory);
    }
    // 文件的其他硬链接可以从清单之外写入；目录自身的正常链接计数不受此限。
    if meta.nlink() != 1 {
        return Err(conflict());
    }
    if meta.is_file() {
        return regular(file, sync);
    }
    if meta.is_symlink() {
        return Ok(Kind::Link(readlinkat(file, "", Vec::new())?.into_bytes()));
    }
    Err(conflict())
}

struct Walk<F> {
    prefix: String,
    visit: F,
    sync: bool,
}

impl<F: FnMut(&str, &File) -> io::Result<bool>> Walk<F> {
    fn children(&mut self, directory: &File) -> io::Result<()> {
        let before = FileMark::capture(directory)?;
        let start = self.prefix.len();
        for name in names(directory)? {
            let held = pinned(directory, &name)?;
            self.child(&name, &held)?;
            self.prefix.truncate(start);
        }
        // 单叶有效不能证明整棵树没变化；枚举前后还须复查父目录。
        if before != FileMark::capture(directory)? {
            return Err(conflict());
        }
        if self.sync {
            // 发布前从叶到根同步，校验与撤销不重写已有文件。
            directory.sync_all()?;
        }
        Ok(())
    }

    fn child(&mut self, name: &str, held: &File) -> io::Result<()> {
        if !self.prefix.is_empty() {
            self.prefix.push('/');
        }
        self.prefix.push_str(name);
        // 先让调用者核对该路径，再打开子目录；未签发的目录不遍历。
        if (self.visit)(&self.prefix, held)? {
            let child = File::open(descriptor(held))?;
            self.children(&child)?;
        }
        Ok(())
    }
}

// 私有部署与资源校验也按固定句柄枚举。回调只决定是否进入真实目录。
pub(super) fn walk(directory: &File, visit: impl FnMut(&str, &File) -> io::Result<bool>) -> io::Result<()> {
    Walk { prefix: String::new(), sync: false, visit }.children(directory)
}

pub(super) fn issue(directory: &File) -> io::Result<Inventory> {
    let mut entries = Inventory::new();
    // 签发时登记全树，验证时只接受这些已知的相对路径。
    Walk {
        prefix: String::new(),
        sync: true,
        visit: |path: &str, file: &File| {
            let (node, _) = observe(file, true)?;
            let is_dir = node.kind == Kind::Directory;
            entries.insert(path.into(), node);
            Ok(is_dir)
        },
    }
    .children(directory)?;
    Ok(entries)
}

pub(super) fn check(directory: &File, entries: &Inventory, exact: bool) -> io::Result<Marks> {
    let mut marks = Marks::new();
    Walk {
        prefix: String::new(),
        sync: false,
        visit: |path: &str, file: &File| {
            let expected = entries.get(path).ok_or_else(conflict)?;
            let (node, mark) = observe(file, false)?;
            if expected != &node {
                return Err(conflict());
            }
            let is_dir = mark.directory;
            marks.insert(path.into(), mark);
            Ok(is_dir)
        },
    }
    .children(directory)?;
    // 正式树必须完整；隔离树允许此前已验证并解除的叶名缺失。
    if exact && marks.len() != entries.len() {
        return Err(conflict());
    }
    Ok(marks)
}
