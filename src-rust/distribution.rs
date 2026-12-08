//! 定位启动器随包分发的资源，独立于用户活动数据和当前调用目录。
use std::{
    fs, io,
    path::{Path, PathBuf},
};

// 安装包在 bin/，轻量包在 target/release/；两种布局都可以整体移动。
fn layout(exe: &Path) -> Option<(&Path, bool)> {
    if let Some(bin) = exe.parent().filter(|p| p.ends_with("bin")) {
        return bin.parent().map(|root| (root, true));
    }
    exe.ancestors().nth(3).filter(|_| exe.ends_with("target/release/ssmt4-linux")).map(|root| (root, false))
}

/// 源码检出只可供调试构建使用；发布程序移出已知安装布局后没有可信的资源根。
pub(crate) fn application() -> io::Result<Option<(PathBuf, bool)>> {
    let exe = std::env::current_exe()?;
    let found = layout(&exe).map(|(root, installed)| (root.to_owned(), installed));
    Ok(found.or_else(|| cfg!(debug_assertions).then(|| (PathBuf::from(env!("CARGO_MANIFEST_DIR")), false))))
}

/// 历史协议数据随应用分发而不编入可执行文件，不能在玩家的数据卷或当前目录查找。
pub(crate) fn bundled_sources<T: serde::de::DeserializeOwned>(file: &str) -> io::Result<T> {
    let (root, _) = application()?.ok_or_else(|| io::Error::other("无法定位随程序分发的历史来源配置"))?;
    let path = root.join("electron/downloads").join(file);
    let bytes = fs::read(&path).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?;
    toml::from_slice(&bytes).map_err(|e| io::Error::other(format!("{}：{e}", path.display())))
}

#[test]
fn shipped_bundle_root_follows_the_relocated_binary() {
    let moved = Path::new("/mnt/应用 副本");
    assert_eq!(layout(&moved.join("target/release/ssmt4-linux")), Some((moved, false)));
    assert_eq!(layout(&moved.join("bin/ssmt4-linux")), Some((moved, true)));
    assert_eq!(layout(&moved.join("unrelated/release/ssmt4-linux")), None);
}

pub fn manifests(root: &Path) -> io::Result<Vec<String>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        if let Some(path) = manifest(entry?)? {
            paths.push(path);
        }
    }
    // 固定顺序让不同文件系统得到同一登记结果。
    paths.sort();
    Ok(paths)
}

// 目录或清单的权限错误需要反馈给维护者，只有不存在的清单可直接跳过。
fn manifest(entry: fs::DirEntry) -> io::Result<Option<String>> {
    if !entry.file_type()?.is_dir() {
        return Ok(None);
    }
    let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
        return Ok(None);
    };
    let path = entry.path().join("sources.toml");
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_file().then(|| format!("{name}/sources.toml"))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
