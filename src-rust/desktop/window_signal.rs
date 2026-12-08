//! 私有关闭套接字只通知窗口退出，不参与业务请求或关闭确认。

use rustix::io::{Errno, FdFlags, fcntl_dupfd_cloexec, fcntl_setfd, retry_on_intr};
use rustix::net::{SendFlags, send};
use std::io;
use std::os::{
    fd::{AsRawFd, OwnedFd},
    unix::{net::UnixStream, process::CommandExt},
};
use std::process::Command;

pub(super) fn arrange(command: &mut Command) -> io::Result<UnixStream> {
    let (host, peer) = UnixStream::pair()?;
    // 保留 3/4 给运行时包装器，不把其他描述符带进窗口。
    let peer: OwnedFd = if peer.as_raw_fd() > 4 { peer.into() } else { fcntl_dupfd_cloexec(&peer, 5)? };
    command.env("SSMT4_DESKTOP_WINDOW_FD", peer.as_raw_fd().to_string());
    // SAFETY: fork 后只为专用套接字关闭 CLOEXEC，不修改父进程的描述符。
    unsafe { command.pre_exec(move || fcntl_setfd(&peer, FdFlags::empty()).map_err(Into::into)) };
    Ok(host)
}

pub(super) fn request_close(host: &UnixStream) -> io::Result<()> {
    let delivery = retry_on_intr(|| send(host, b"Q", SendFlags::NOSIGNAL | SendFlags::DONTWAIT));
    match delivery {
        // 关闭命令和窗口退出可能同时发生；实际退出状态由监督者独立收回。
        Ok(_) | Err(Errno::PIPE | Errno::CONNRESET) => Ok(()),
        Err(error) => Err(error.into()),
    }
}
