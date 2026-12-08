//! 游戏标识按原文映射到 games 目录中的单个文件，可包含中文、空格和点号。

use rustix::fs::{Mode, OFlags, openat};
use std::{ffi::OsStr, fs, io, path::Path};

/// 锁定配置根后固定 games 目录，目录名发生替换也不会重定向备份或原子写入。
pub(in crate::server) fn open_directory(root: &fs::File) -> io::Result<fs::File> {
    Ok(openat(root, "games", OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into())
}

/// 不接受路径或控制字符，避免不同标识经过路径规范化后落到同一文件。
pub(in crate::server) fn check_id(id: &str) -> io::Result<()> {
    let single_name = Path::new(id).file_name() == Some(OsStr::new(id));
    if !single_name || id.trim().is_empty() || id.contains('\\') || id.chars().any(char::is_control) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, format!("无效的游戏标识 {id:?}")));
    }
    Ok(())
}
