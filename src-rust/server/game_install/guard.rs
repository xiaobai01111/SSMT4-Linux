//! 启动和会改变安装状态的操作跨进程共用同一把游戏锁。

use super::{layout, manifest};
use crate::server::game_launch::session;
use rustix::fs::{FlockOperation, Mode, OFlags, ResolveFlags, flock, openat2};
use std::{fs::File, io, os::unix::fs::MetadataExt};

// 状态查询只打开既有锁文件；没有启动过的游戏不会凭查询留下锁文件。
fn game_file(games: &File, id: &str, create: bool) -> io::Result<File> {
    if !manifest::valid_id(id) {
        return Err(io::Error::other("无效的游戏标识"));
    }
    let flags =
        OFlags::RDWR | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC | if create { OFlags::CREATE } else { OFlags::empty() };
    let mode = if create { Mode::RUSR | Mode::WUSR } else { Mode::empty() };
    let policy = ResolveFlags::BENEATH | ResolveFlags::NO_SYMLINKS | ResolveFlags::NO_XDEV;
    let file = File::from(openat2(games, format!(".use-{id}"), flags, mode, policy)?);
    // 同一目录可能存在其他应用创建的条目，不能让外部文件冒充安装锁。
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(io::Error::other("游戏操作锁身份异常"));
    }
    Ok(file)
}

pub(crate) fn lookup(id: &str) -> io::Result<Option<File>> {
    use crate::server::{
        filesystem::{UserDirs, open_existing},
        task_cache,
    };
    let data = open_existing(&UserDirs::current()?.data_dir());
    let games = data.and_then(|dir| task_cache::local_child(&dir, "Game".as_ref()));
    match games {
        Ok(games) => lookup_at(&games, id),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn lookup_at(games: &File, id: &str) -> io::Result<Option<File>> {
    match game_file(games, id, false) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// 游戏与维护互斥；失去 Linux 文件锁时也要核对已发布的会话是否仍存活。
pub(crate) fn game(id: &str) -> io::Result<File> {
    game_at(&layout::game_root()?, id)
}

pub(crate) fn game_at(games: &File, id: &str) -> io::Result<File> {
    let file = game_file(games, id, true)?;
    exclusive(&file)?;
    Ok(file)
}

// 同一个自定义 Prefix 可能被多个游戏引用，目录锁独立于游戏 ID。
pub(crate) fn exclusive(file: &File) -> io::Result<()> {
    flock(file, FlockOperation::NonBlockingLockExclusive).map_err(|error| {
        if error == rustix::io::Errno::WOULDBLOCK {
            return busy();
        }
        error.into()
    })?;
    // 锁持有人可能已经退出，而隔离组仍有后代；这种情况同样阻止写操作。
    session::check_idle(file)
}

pub(crate) fn busy() -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, crate::UiIssue::new("GAME_OR_PREFIX_BUSY", "游戏或前缀正在使用，请稍后重试。"))
}
