//! 配置打开和存储迁移共用同一项 SQLite 文件检查。
//! 主库和日志都可能通过路径别名指向另一个布局，不能只校验配置目录。
//! 验证只观察目录项，不会创建主库或隐式移除日志。

use super::DATABASE_FILE;
use crate::server::filesystem::mount_id;
use rustix::fs::{AtFlags, FileType, StatxFlags, statx};
use rustix::io::Errno;
use std::{borrow::Cow, ffi::OsStr, fs::File, io};

// 固定库名用静态字符串，测试或独立库名才需要拼接后缀。
const SIDECARS: [(&str, &str); 3] = [("ssmt4.sqlite3-wal", "-wal"), ("ssmt4.sqlite3-shm", "-shm"), ("ssmt4.sqlite3-journal", "-journal")];

/// 查询目录项，避免打开又关闭 SQLite 正在加锁的数据库文件。
fn checked_file(directory: &File, name: &OsStr, isolated_mount: Option<u64>) -> io::Result<bool> {
    // 文件级绑定挂载不增加链接计数，开发模式必须同时核对挂载号。
    let flags = if isolated_mount.is_some() { StatxFlags::TYPE | StatxFlags::NLINK | StatxFlags::MNT_ID } else { StatxFlags::TYPE };
    let file = match statx(directory, name, AtFlags::SYMLINK_NOFOLLOW, flags) {
        Ok(file) => file,
        Err(Errno::NOENT) => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    // 缺少请求的字段不能被解释为已通过隔离检查。
    if file.stx_mask & flags.bits() != flags.bits()
        || FileType::from_raw_mode(file.stx_mode.into()) != FileType::RegularFile
        || isolated_mount.is_some_and(|id| file.stx_nlink != 1 || file.stx_mnt_id != id)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{} 不是当前布局中的普通 SQLite 文件；请核对路径、硬链接和挂载", name.to_string_lossy(),),
        ));
    }
    Ok(true)
}

fn first_sidecar<'a>(directory: &File, database: &'a OsStr, isolated_mount: Option<u64>) -> io::Result<Option<Cow<'a, OsStr>>> {
    // 即使已发现一个有效日志，也继续检查剩余名称是否被链接替换。
    let mut first = None;
    for (standard, suffix) in SIDECARS {
        let name = if database == DATABASE_FILE {
            Cow::Borrowed(OsStr::new(standard))
        } else {
            let mut name = database.to_os_string();
            name.push(suffix);
            Cow::Owned(name)
        };
        if checked_file(directory, &name, isolated_mount)? && first.is_none() {
            first = Some(name);
        }
    }
    Ok(first)
}

fn check_files(directory: &File, database: &OsStr, isolated: bool) -> io::Result<bool> {
    // 先读日志，再判定主库缺失，避免误判刚被另一进程创建的主库。
    let isolated_mount = isolated.then(|| mount_id(directory)).transpose()?;
    let sidecar = first_sidecar(directory, database, isolated_mount)?;
    let present = checked_file(directory, database, isolated_mount)?;
    if !present && let Some(name) = sidecar {
        return Err(io::Error::other(format!("发现 SQLite 日志 {}，缺少可核验的主库，请离线核对", name.to_string_lossy(),)));
    }
    Ok(present)
}

pub(crate) fn database_file_exists(directory: &File, isolated: bool) -> io::Result<bool> {
    check_files(directory, OsStr::new(DATABASE_FILE), isolated)
}

pub(crate) fn check_storage_database(directory: &File) -> io::Result<()> {
    database_file_exists(directory, crate::development_resources().is_some()).map(drop)
}

// 重置在 SQLite 清理后调用此项，任何残留的日志都使发布停止。
#[cfg(ssmt4_database_dev)]
pub(crate) fn first_database_sidecar(directory: &File) -> io::Result<Option<Cow<'static, OsStr>>> {
    first_sidecar(directory, OsStr::new(DATABASE_FILE), None)
}

// 直接打开数据库的调用者也必须采用与配置入口相同的文件检查。
#[cfg(ssmt4_database_dev)]
pub(crate) fn check_development_database_path(path: &std::path::Path) -> io::Result<()> {
    let name = path.file_name().ok_or_else(|| io::Error::other("数据库文件名为空"))?;
    let parent = path.parent().filter(|parent| !parent.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
    let directory = super::super::filesystem::open_existing(parent)?;
    check_files(&directory, name, true).map(drop)
}
