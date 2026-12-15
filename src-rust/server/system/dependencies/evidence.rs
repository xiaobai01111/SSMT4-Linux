//! 可执行文件或包名只补充“已找到”状态，不替代实际的检测结果。
use super::{
    check_executable,
    packages::{self, Packages},
};
use serde_json::Value;
use std::{
    env,
    path::{Path, PathBuf},
};

// 仅声明可以从文件和包名补证的组件。用户总线、cgroup 和桌面进程不依赖安装包推断。
struct Component {
    key: &'static str,
    program: Option<&'static str>,
    aliases: &'static [&'static str],
}

const fn component(key: &'static str, program: Option<&'static str>, aliases: &'static [&'static str]) -> Component {
    Component { key, program, aliases }
}

// 同一依赖可能对应不同发行版的拆包，按精确名称匹配。
const COMPONENTS: &[Component] = &[
    // 库的 ABI 必须由原生装载验证，不能通过同目录的工具代替。
    component("libarchive", None, &["libarchive", "libarchive13", "libarchive13t64"]),
    component(
        "vulkan",
        None,
        &[
            "libvulkan1",
            "vulkan-loader",
            "vulkan-icd-loader",
            "mesa-vulkan-drivers",
            "vulkan-intel",
            "vulkan-radeon",
            "vulkan-nouveau",
            "vulkan-swrast",
            "vulkan-virtio",
            "libvulkan_intel",
            "libvulkan_radeon",
            "libvulkan_lvp",
            "libvulkan_nouveau",
        ],
    ),
    component("bsdtar", Some("bsdtar"), &["libarchive-tools", "bsdtar", "libarchive"]),
    component("getent", Some("getent"), &["libc-bin", "glibc", "glibc-common"]),
    component("umu", Some("umu-run"), &["umu-launcher", "python3-umu-launcher"]),
    component("systemdRun", Some("systemd-run"), &["systemd"]),
    component("systemctl", Some("systemctl"), &["systemd"]),
    component("bwrap", Some("bwrap"), &["bubblewrap", "bubblewrap-suid"]),
    component("gamemode", Some("gamemoderun"), &["gamemode", "gamemode-daemon", "gamemoded", "libgamemode0", "libgamemodeauto0"]),
    component("mangohud", Some("mangohud"), &["mangohud"]),
    component("gamescope", Some("gamescope"), &["gamescope"]),
    component("cp", Some("cp"), &["coreutils", "coreutils-single"]),
];

// 每用户目录限定为单层本地账户名，排除相对路径与空段。
fn valid_user(name: &str) -> bool {
    let first = name.bytes().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_');
    first && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

fn directories(root: &Path, home: &Path, (user, state): (&str, &Path)) -> Vec<PathBuf> {
    let bins = [
        "usr/local/bin",
        "usr/local/sbin",
        "usr/bin",
        "usr/sbin",
        "bin",
        "sbin",
        "run/current-system/sw/bin",
        "run/current-system/profile/bin",
        "nix/var/nix/profiles/default/bin",
    ];
    let mut dirs = Vec::from(bins.map(|bin| root.join(bin)));
    // 当前 profile 可以是链接；不能把任意用户名当成一段路径拼接。
    if valid_user(user) {
        dirs.push(root.join("etc/profiles/per-user").join(user).join("bin"));
    }
    // HOME 不可用时仍保留系统级和显式 XDG 目录的证据。
    if home.is_absolute() {
        dirs.extend([".local/bin", ".nix-profile/bin", ".guix-profile/bin", ".guix-home/profile/bin"].map(|dir| home.join(dir)));
    }
    // 新式 Nix 支持 XDG 状态目录，不扫描 store 或历史世代。
    let state = if state.is_absolute() { state.to_owned() } else { home.join(".local/state") };
    if state.is_absolute() {
        dirs.extend([state.join("nix/profile/bin"), state.join("nix/profiles/profile/bin")]);
    }
    dirs
}

impl Component {
    fn found(&self, packages: &Packages, dirs: &[PathBuf]) -> bool {
        // 只检查文件类型及有效身份的执行权限，绝不实际运行候选入口。
        self.aliases.iter().any(|name| packages.contains(*name))
            || self.program.is_some_and(|program| dirs.iter().any(|dir| check_executable(&dir.join(program)).is_ok()))
    }
}

fn supplement(snapshot: &mut Value, dirs: &[PathBuf], load: impl FnOnce() -> Packages) {
    // 一份快照至多查询一次；所有工具已验证时不读取包数据库。
    let names = std::cell::LazyCell::new(load);
    for entry in COMPONENTS {
        let Some(status) = snapshot.get_mut(entry.key) else { continue };
        if status != "available" && entry.found(&names, dirs) {
            *status = Value::String("present".to_owned());
        }
    }
}

pub(super) fn desktop(snapshot: &mut Value) {
    // 真实入口固定系统根，测试才会通过内部函数提供独立目录。
    let root = Path::new("/");
    let home = env::home_dir().unwrap_or_default();
    let user = env::var("USER").unwrap_or_default();
    let state = env::var_os("XDG_STATE_HOME").unwrap_or_default();
    let dirs = directories(root, &home, (&user, Path::new(&state)));
    supplement(snapshot, &dirs, || packages::installed(root));
}

#[cfg(test)]
mod tests;
