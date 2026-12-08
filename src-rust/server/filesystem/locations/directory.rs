//! 布局索引、会话锁和恢复标识共用固定目录。升级只改目录名，不复制锁或重建索引。
use super::{
    INDEX, LEGACY_INDEX, State, binding,
    control::{check_owned, try_exclusive},
    defaults, user_dir,
};
use rustix::fs::{RenameFlags, renameat_with};
use std::{fs::File, io, os::unix::fs::MetadataExt, path::Path};

// 新旧索引都必须逐级核对所有者，避免升级时接管其他用户的目录。
fn child(parent: &File, name: &str, create: bool) -> io::Result<File> {
    let open = if create { user_dir::open_child } else { user_dir::open_existing_child };
    let dir = open(parent, Path::new(name))?;
    check_owned(&dir.metadata()?)?;
    Ok(dir)
}

fn current(base: &File, create: bool) -> io::Result<File> {
    let data = child(base, user_dir::DATA, create)?;
    child(&data, INDEX, create)
}

// 只有 ENOENT 表示可以初始化；符号链接、错误类型和权限问题都保留现场。
fn optional(result: io::Result<File>) -> io::Result<Option<File>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn same(left: &File, right: &File) -> io::Result<bool> {
    let (a, b) = (left.metadata()?, right.metadata()?);
    Ok((a.dev(), a.ino()) == (b.dev(), b.ino()))
}

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "新旧存储索引目录冲突，未覆盖任何目录")
}

/// 只读取布局或恢复标识时不创建目录；并发改名期间打开的两个名字可能是同一对象。
pub(crate) fn existing(base: &File) -> io::Result<File> {
    let old = optional(child(base, LEGACY_INDEX, false))?;
    let active = current(base, false);
    let Some(old) = old else { return active };
    match optional(active)? {
        None => Ok(old),
        Some(dir) if same(&old, &dir)? => Ok(dir),
        Some(_) => Err(conflict()),
    }
}

fn offline(old: &File) -> io::Result<Option<File>> {
    // 尚未启动业务的旧布局可以没有 sessions；持有旧索引锁时不会有人新建租约。
    let lease = optional(child(old, "sessions", false))?;
    if let Some(file) = &lease
        && !try_exclusive(file)?
    {
        return Err(io::Error::new(io::ErrorKind::WouldBlock, "请先关闭使用旧存储目录的会话，再重试升级"));
    }
    Ok(lease)
}

fn upgrade(base: &File, old: File) -> io::Result<File> {
    old.lock()?;
    // 另一启动进程可能已完成改名。等待旧锁后，以目录身份而不是路径猜测结果。
    let Some(named) = optional(child(base, LEGACY_INDEX, false))? else {
        return if same(&old, &current(base, false)?)? { Ok(old) } else { Err(conflict()) };
    };
    if !same(&old, &named)? {
        return Err(conflict());
    }
    // 旧索引锁保护名字，旧会话锁保护正在使用该索引的业务；两者都持有才可升级。
    let _lease = offline(&old)?;
    let data = child(base, user_dir::DATA, true)?;
    // NOREPLACE 保留已有的同名目录（即使它是空的），两个父目录均同步后才交付锁。
    renameat_with(base, LEGACY_INDEX, &data, INDEX, RenameFlags::NOREPLACE).map_err(|e| match e {
        rustix::io::Errno::EXIST => conflict(),
        rustix::io::Errno::XDEV => io::Error::other("新旧存储索引不在同一挂载点，无法原子升级；旧目录已保留"),
        _ => e.into(),
    })?;
    data.sync_all()?;
    base.sync_all()?;
    Ok(old)
}

/// 返回的句柄已经持有排他索引锁；首次创建与旧布局升级沿用同一锁序。
pub(super) fn locked(path: &Path) -> io::Result<File> {
    let base = user_dir::open_existing(path)?;
    check_owned(&base.metadata()?)?;
    if let Some(old) = optional(child(&base, LEGACY_INDEX, false))? {
        return upgrade(&base, old);
    }
    let dir = match optional(current(&base, false))? {
        Some(dir) => dir,
        None if binding::first_use(path, &State::default(), None)? => current(&base, true)?,
        None => return Err(binding::unverified("layout", &defaults(path).data, "找不到固定索引，但默认目录已有业务数据")),
    };
    dir.lock()?;
    Ok(dir)
}
