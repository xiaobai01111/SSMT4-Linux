//! Steam 自身的安装目录和库清单共同决定扫描位置，外接库无需放在主目录内。

use regex::Regex;
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::LazyLock,
};

// 优先使用发行包约定的根。Steam 的快捷方式和实际安装目录可能同时存在。
const ROOTS: &[&str] = &[
    ".local/share/Steam",
    ".steam",
    ".steam/root",
    ".steam/steam",
    ".steam/debian-installation",
    ".var/app/com.valvesoftware.Steam/data/Steam",
    ".var/app/com.valvesoftware.Steam/.local/share/Steam",
    "snap/steam/common/.local/share/Steam",
    "snap/steam/common/.steam/root",
];

// 新版 VDF 使用 path 字段，旧版用编号直接保存绝对路径。跳过注释和 apps 里的数字。
static LIBRARY_PATH: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)//[^\n]*|"(?:path|[0-9]+)"\s*"(/(?:\\.|[^"\\])*)""#).expect("固定的库路径表达式"));

fn library_paths(text: &str) -> impl Iterator<Item = PathBuf> + '_ {
    LIBRARY_PATH.captures_iter(text).filter_map(|capture| {
        let path = capture.get(1)?.as_str();
        Some(PathBuf::from(path.replace(r#"\\"#, r#"\"#).replace(r#"\""#, "\"")))
    })
}

fn libraries(root: &Path) -> Vec<PathBuf> {
    let mut libraries = vec![root.to_owned()];
    // 较旧的 Steam 把库清单放在 config；只读到其中一个也足以发现挂载盘。
    for filename in ["steamapps/libraryfolders.vdf", "config/libraryfolders.vdf"] {
        if let Ok(text) = fs::read_to_string(root.join(filename)) {
            libraries.extend(library_paths(&text));
        }
    }
    libraries
}

fn steam_roots(home: &Path, data: &Path) -> BTreeSet<PathBuf> {
    let mut roots: Vec<_> = ROOTS.iter().map(|suffix| home.join(suffix)).collect();
    roots.push(data.join("Steam"));
    roots.extend(env::var_os("STEAM_COMPAT_CLIENT_INSTALL_PATH").map(PathBuf::from).filter(|p| p.is_absolute()));
    // 同一 Steam 根有多种别名。库清单只读一次，也不递归扫描整块磁盘。
    roots.into_iter().filter_map(|p| p.canonicalize().ok()).collect()
}

fn system_tools() -> Vec<PathBuf> {
    // 遵循发行版的 XDG 系统数据路径，包含 /usr/local 安装的兼容工具。
    let system = env::var_os("XDG_DATA_DIRS").filter(|v| !v.is_empty()).unwrap_or_else(|| "/usr/local/share:/usr/share".into());
    env::split_paths(&system).filter(|p| p.is_absolute()).map(|p| p.join("steam/compatibilitytools.d")).collect()
}

pub(super) fn folders(home: &Path, data: &Path) -> Vec<PathBuf> {
    let roots = steam_roots(home, data);
    let mut mounts: BTreeSet<_> = roots.iter().flat_map(|root| libraries(root)).collect();
    // Steam 启动的进程还可能通过环境获得其他可用的库根。
    if let Some(extra) = env::var_os("STEAM_COMPAT_LIBRARY_PATHS") {
        mounts.extend(env::split_paths(&extra).filter(|p| p.is_absolute()));
    }
    // 第三方兼容工具和通过 Steam 下载的官方运行时是同一个库的两个不同子目录。
    let mut folders: Vec<_> =
        mounts.into_iter().flat_map(|root| [root.join("compatibilitytools.d"), root.join("steamapps/common")]).collect();
    folders.extend(system_tools());
    folders
}
