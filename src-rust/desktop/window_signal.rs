//! 每轮独立的窗口控制连接。宿主发出关窗请求，窗口只可回复本轮的关闭、重启或救援回执。

use rustix::io::{Errno, FdFlags, fcntl_dupfd_cloexec, fcntl_setfd, retry_on_intr};
use rustix::net::{SendFlags, send};
use std::io::{self, Read};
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

// 先回收子进程再读取。最多 R + C + 36 字节 UUID，额外读取一字节用来识别超长帧。
// 未收到 EOF 或收到截断、重复、跨轮次的回执都不能确认成功。
fn receipt(host: &UnixStream) -> io::Result<Vec<u8>> {
    host.set_nonblocking(true)?;
    let mut bytes = Vec::new();
    match host.take(39).read_to_end(&mut bytes) {
        Ok(_) => Ok(bytes),
        Err(e) if matches!(e.kind(), io::ErrorKind::ConnectionReset | io::ErrorKind::WouldBlock) => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub(super) fn completion(host: &UnixStream, session: &str) -> io::Result<(bool, bool)> {
    // 隔离档案不能确认正常封存，但允许明确请求重启。关闭确认必须带本轮标识。
    let expected = session.as_bytes();
    Ok(match receipt(host)?.as_slice() {
        [b'R'] => (true, false),
        [b'C', id @ ..] if id == expected => (false, true),
        [b'R', b'C', id @ ..] if id == expected => (true, true),
        _ => (false, false),
    })
}

// 救援连接只接受 T 加本轮随机令牌，普通窗口的 R 或 C 帧没有重试权限。
pub(super) fn retried(host: &UnixStream, token: &str) -> io::Result<bool> {
    Ok(receipt(host)?.strip_prefix(b"T") == Some(token.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn controls(bytes: &[u8]) -> io::Result<UnixStream> {
        let (host, mut peer) = UnixStream::pair()?;
        peer.write_all(bytes)?;
        Ok(host)
    }

    #[test]
    fn only_complete_frames_from_this_session_can_confirm_or_restart() -> io::Result<()> {
        for bytes in ["", "RCold", "RR", "Tthis", "CthisCthis", "RC", "CthisR"] {
            assert_eq!(completion(&controls(bytes.as_bytes())?, "this")?, (false, false));
        }
        assert_eq!(completion(&controls(b"RCthis")?, "this")?, (true, true));
        assert_eq!(completion(&controls(b"Cthis")?, "this")?, (false, true));
        assert_eq!(completion(&controls(b"R")?, "this")?, (true, false));
        assert!(retried(&controls(b"Tthis")?, "this")?);
        assert!(!retried(&controls(b"Told")?, "this")?);
        Ok(())
    }

    #[test]
    fn still_open_peer_cannot_delay_or_authorize_restart() -> io::Result<()> {
        let (host, mut peer) = UnixStream::pair()?;
        peer.write_all(b"R")?;
        assert_eq!(completion(&host, "this")?, (false, false));
        Ok(())
    }
}
