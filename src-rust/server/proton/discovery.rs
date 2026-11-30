//! 启动器保留各自的安装根，扫描结果使用其来源名和真实目录去重。

use super::steam;
use std::{
    env,
    path::{Path, PathBuf},
};

// XDG 相对路径没有约定的基目录。原生应用使用默认位置，沙盒应用各有自己的数据根。
fn xdg(key: &str, default: PathBuf) -> PathBuf {
    env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute()).unwrap_or(default)
}

pub(super) fn folders(home: &Path) -> Vec<(PathBuf, &'static str)> {
    let data = xdg("XDG_DATA_HOME", home.join(".local/share"));
    let config = xdg("XDG_CONFIG_HOME", home.join(".config"));
    // UMU 的自定义根同时包含自身的工具集及兼容 Steam 的安装目录。
    let umu = xdg("UMU_FOLDERS_PATH", data.clone());
    let flatpak = home.join(".var/app");
    // Steam 放在最前面，同一版本被多个启动器通过链接发现时保留 Steam 的来源。
    let mut paths: Vec<_> = steam::folders(home, &data).into_iter().map(|p| (p, "Steam")).collect();
    paths.extend([
        (config.join("heroic/tools/proton"), "Heroic"),
        (flatpak.join("com.heroicgameslauncher.hgl/config/heroic/tools/proton"), "Heroic"),
        (data.join("lutris/runners/wine"), "Lutris"),
        (flatpak.join("net.lutris.Lutris/data/lutris/runners/wine"), "Lutris"),
        (data.join("bottles/runners"), "Bottles"),
        (flatpak.join("com.usebottles.bottles/data/bottles/runners"), "Bottles"),
        (umu.join("umu/compatibilitytools"), "UMU"),
        (umu.join("Steam/compatibilitytools.d"), "Steam"),
    ]);
    // 只扫描存在且可解析的目录；不同启动器共享同一目录时只枚举一次。
    let mut seen = std::collections::HashSet::new();
    paths.retain(|(path, _)| path.canonicalize().is_ok_and(|real| seen.insert(real)));
    paths
}
