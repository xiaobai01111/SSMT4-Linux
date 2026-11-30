//! 桌面助手转发给当前宿主；命令行直启才拥有自己的全局写者。

use super::warning::Kind;
use crate::logging::{Event, Level, Logger, Policy, business::relay::Relay};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsStr,
    io,
    os::fd::FromRawFd,
    os::unix::net::UnixStream,
    time::{Duration, Instant},
};

pub(in crate::server::game_launch) const FD_ENV: &str = "SSMT4_GAME_LOG_FD";

pub(super) enum Writer {
    Desktop(Relay),
    Standalone(Logger),
    Unavailable,
}

impl Writer {
    pub(super) fn begin() -> Self {
        // 桌面明确传入 fd 时禁止自启备用会话，否则会把运行日志切成两份。
        if env::var_os(FD_ENV).as_deref() != Some(OsStr::new("3")) {
            return Self::Standalone(Logger::for_user(Policy::development(development())));
        }
        desktop_stream().and_then(|stream| Relay::start(stream).ok()).map_or(Self::Unavailable, Self::Desktop)
    }

    pub(super) fn submit(&self, event: Event) -> io::Result<()> {
        match self {
            Self::Desktop(relay) => relay.submit(event),
            Self::Standalone(logger) => logger.external(event),
            Self::Unavailable => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    pub(super) fn finish(&self) -> Option<Kind> {
        // 游戏已经退出，不让宿主通道无限推迟业务回执。
        let wait = Duration::from_millis(500);
        match self {
            Self::Desktop(relay) => relay.flush(Instant::now() + wait).err().map(relay_failure),
            Self::Standalone(logger) => logger.flush(wait).err().map(|_| Kind::OutputIncomplete),
            Self::Unavailable => Some(Kind::RelayUnavailable),
        }
    }
}

fn relay_failure(error: io::Error) -> Kind {
    // 等到期限不等于连接断开，也不等于此前接受的记录已丢失。
    if error.kind() == io::ErrorKind::TimedOut { Kind::RelayTimeout } else { Kind::RelayUnavailable }
}

fn desktop_stream() -> Option<UnixStream> {
    // 固定的私有 socket 不得被 Node、游戏进程或前置脚本继承。
    let flags = unsafe { libc::fcntl(3, libc::F_GETFD) };
    if flags < 0 || unsafe { libc::fcntl(3, libc::F_SETFD, flags | libc::FD_CLOEXEC) } < 0 {
        return None;
    }
    let domain = socket_option(libc::SO_DOMAIN)?;
    let kind = socket_option(libc::SO_TYPE)?;
    if (domain, kind) != (libc::AF_UNIX, libc::SOCK_STREAM) {
        return None;
    }
    // 校验类型之后才取得所有权；普通文件或非 Unix 连接不能成为日志输出。
    let stream = unsafe { UnixStream::from_raw_fd(3) };
    // 类型正确但没有对端的 socket 也不能用于转发。
    stream.peer_addr().ok()?;
    Some(stream)
}

fn socket_option(name: libc::c_int) -> Option<libc::c_int> {
    let mut value = 0;
    let mut length = std::mem::size_of_val(&value) as libc::socklen_t;
    let result = unsafe { libc::getsockopt(3, libc::SOL_SOCKET, name, (&mut value as *mut libc::c_int).cast(), &mut length) };
    (result == 0 && length as usize == std::mem::size_of_val(&value)).then_some(value)
}

fn development() -> bool {
    env::var_os("SSMT4_DESKTOP_PORT").is_some()
}

pub(in crate::server::game_launch) fn native_settings() -> Value {
    // 同一门限供 Wine、DXVK、VKD3D 等适配器使用，显式游戏环境仍然优先。
    let level = Level::development_level(development());
    json!({"captureOutputs": true, "runtime.wine": level, "graphics.dxvk": level, "graphics.vkd3d": level,
        "graphics.dxvk.nvapi": level, "graphics.vulkan.loader": level, "runtime.gstreamer": level,
        "application.resource": level})
}
