//! 运行时身份绑定本机规范路径字节；安装器列表不接受页面提供的路径、命令或环境。

use super::hex;
use crate::UiIssue;
use crate::server::{game_launch::runtime::installer_policy, proton::installer_runtimes};
use rustix::fs::{Access, AtFlags, CWD, accessat};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env, fs, io,
    path::{Path, PathBuf},
    ptr,
};

#[derive(Serialize)]
pub(super) struct Runtime {
    key: String,
    path: String,
    name: String,
    // 进程启动使用原始路径；展示时的有损转码不能改变实际执行文件。
    #[serde(skip)]
    actual: PathBuf,
}

fn executable(p: &Path) -> bool {
    // 元数据可读不代表能由桌面进程执行；检查当前有效身份的执行权限。
    fs::metadata(p).is_ok_and(|m| m.is_file()) && accessat(CWD, p, Access::EXEC_OK, AtFlags::EACCESS).is_ok()
}

pub(super) fn candidates() -> io::Result<Vec<Runtime>> {
    let mut seen = HashSet::new();
    let mut items = Vec::new();
    let kind = installer_policy()?.component()?;
    let entry = kind.executable().ok_or_else(|| io::Error::other("安装运行环境缺少可执行入口"))?;
    for (p, name) in installer_runtimes(kind)? {
        // 热拔插的外部运行时不再可用；别名或非 UTF-8 的显示形式不影响选中身份。
        let Ok(actual) = p.canonicalize() else {
            continue;
        };
        if !executable(&actual.join(entry)) || !seen.insert(actual.clone()) {
            continue;
        }
        // 路径的原始字节绑定选择键，避免有损展示拼写把两个路径折叠到一个身份。
        let key = hex(Sha256::digest(actual.as_os_str().as_encoded_bytes()));
        items.push(Runtime { key, path: actual.to_string_lossy().into_owned(), name, actual });
    }
    Ok(items)
}

fn graphical() -> bool {
    // 不能只信会话类型或 DISPLAY 字符串；失效的端点修正前仍应停在确认页。
    if env::var_os("WAYLAND_DISPLAY").is_some() && wayland_client::Connection::connect_to_env().is_ok() {
        return true;
    }
    // Wayland 不可达不代表同一会话里的 XWayland 或 X11 也不可达。
    if env::var_os("DISPLAY").is_none() {
        return false;
    }
    let Ok(lib) = x11_dl::xlib::Xlib::open() else {
        return false;
    };
    // SAFETY: null 让 Xlib 使用本进程 DISPLAY；只关闭本次成功打开的私有连接。
    unsafe {
        let display = (lib.XOpenDisplay)(ptr::null());
        if display.is_null() {
            return false;
        }
        (lib.XCloseDisplay)(display);
    }
    true
}

fn unavailable(code: &'static str, message: &'static str) -> io::Error {
    io::Error::other(UiIssue::new(code, message))
}

pub(super) fn launcher() -> io::Result<PathBuf> {
    if !graphical() {
        return Err(unavailable("DOWNLOAD_NO_GRAPHICAL_SESSION", "无可连接的图形会话，无法显示安装向导"));
    }
    let policy = installer_policy()?;
    let name = &policy.launcher;
    let path = env::var_os("PATH").ok_or_else(|| unavailable("DOWNLOAD_MISSING_PATH", "PATH 未设置，无法解析安装环境工具"))?;
    // 相对 PATH 不能在切换到含第三方文件的介质目录后生效。
    env::split_paths(&path)
        .filter(|dir| dir.is_absolute())
        .map(|dir| dir.join(name))
        .find(|p| executable(p))
        .ok_or_else(|| unavailable("DOWNLOAD_NO_UMU", "本机未找到资源声明的安装环境工具"))?
        .canonicalize()
}

pub(super) fn selected(key: &str) -> io::Result<(PathBuf, PathBuf)> {
    let launcher = launcher()?;
    // 确认和监督启动各自重新枚举已接受的本地目录；旧的展示项不是路径授权。
    let proton = candidates()?
        .into_iter()
        .find(|r| r.key == key)
        .ok_or_else(|| unavailable("DOWNLOAD_RUNTIME_UNAVAILABLE", "所选本地 Proton 不可用，请重新选择"))?;
    // 兼容层与 Proton 分开传递，调用者用参数和环境启动，无 shell 展开。
    Ok((launcher, proton.actual))
}
