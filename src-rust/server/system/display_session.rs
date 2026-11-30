//! XDG_SESSION_TYPE 声明登录会话类型，DISPLAY 和 WAYLAND_DISPLAY 只描述进程可见的端点。

use super::{Detection, DisplaySession};
use std::{env, ffi::OsStr};

/// 空白变量不构成证据。端点路径可含非 UTF-8 字节，无需将它们转换为字符串。
fn endpoint(value: Option<&OsStr>) -> bool {
    value.is_some_and(|v| !v.as_encoded_bytes().trim_ascii().is_empty())
}

fn classify(kind: Option<&str>, wayland: bool, x11: bool) -> Detection<DisplaySession> {
    use DisplaySession::{NonGraphical, Wayland, X11};
    match (kind.map(str::trim), wayland, x11) {
        (Some("wayland"), _, _) => Detection::Detected(Wayland { x11_display: x11 }),
        (Some("x11"), false, _) => Detection::Detected(X11),
        (Some("tty"), false, false) => Detection::Detected(NonGraphical),
        (Some("x11" | "tty"), _, _) => Detection::Unknown("会话声明与图形端点冲突".into()),
        // 未声明会话时，单独的 DISPLAY 也可能来自 SSH 的 X11 转发。
        (None | Some("" | "unspecified"), _, _) => infer_from_endpoints(wayland, x11),
        (Some(other), _, _) => Detection::Unknown(format!("未识别的 XDG_SESSION_TYPE {other:?}")),
    }
}

/// Wayland 端点支持判断外层协议，同时存在的 X11 地址只作为附加信息保留。
fn infer_from_endpoints(wayland: bool, x11: bool) -> Detection<DisplaySession> {
    if wayland {
        Detection::Detected(DisplaySession::Wayland { x11_display: x11 })
    } else {
        Detection::Unknown("缺少足以判断会话类型的证据".into())
    }
}

pub(super) fn detect() -> Detection<DisplaySession> {
    // 不改变全局环境，测试直接传入同样的三项证据。
    let kind = env::var_os("XDG_SESSION_TYPE");
    let wayland = endpoint(env::var_os("WAYLAND_DISPLAY").as_deref());
    let x11 = endpoint(env::var_os("DISPLAY").as_deref());
    // 类型声明使用 ASCII，非文本声明不能被误认成缺失并回退。
    match kind.as_deref().map(OsStr::to_str) {
        Some(None) => Detection::Unknown("XDG_SESSION_TYPE 不是 UTF-8".into()),
        value => classify(value.flatten(), wayland, x11),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// XWayland 应保留外层 Wayland 类型，X11 端点本身不是 X11 登录会话的证明。
    #[test]
    fn distinguishes_wayland_x11_and_compatible_endpoints() {
        for wayland in [false, true] {
            assert_eq!(classify(Some("wayland"), wayland, true), Detection::Detected(DisplaySession::Wayland { x11_display: true }));
        }
        assert_eq!(classify(None, true, false), Detection::Detected(DisplaySession::Wayland { x11_display: false }));
        assert_eq!(classify(Some("x11"), false, true), Detection::Detected(DisplaySession::X11));
        assert!(matches!(classify(None, false, true), Detection::Unknown(_)));
    }

    /// 只有明确的非图形会话声明才足以报告无图形会话，矛盾的证据保留为未知。
    #[test]
    fn handles_missing_conflicting_and_non_graphical_sessions() {
        assert_eq!(classify(Some("tty"), false, false), Detection::Detected(DisplaySession::NonGraphical));
        for args in [(None, false, false), (Some("tty"), false, true), (Some("x11"), true, true), (Some("other"), true, false)] {
            assert!(matches!(classify(args.0, args.1, args.2), Detection::Unknown(_)));
        }
        assert!(!endpoint(Some(OsStr::new("  "))));
    }
}
