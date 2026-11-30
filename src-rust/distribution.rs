//! 枚举独立资源目录内的普通来源清单，供首次引导与资源索引使用。
use std::{fs, io, path::Path};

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
