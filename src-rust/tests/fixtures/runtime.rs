//! 临时安装和独立开发树都只使用自己明确提供的运行声明。
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

// 临时安装只允许相对的独立文件，避免将测试数据写到目标树外。
fn module_path(value: &toml::Value) -> io::Result<&str> {
    let relative = value.as_str().ok_or_else(|| io::Error::other("模块路径必须是字符串"))?;
    if !relative.ends_with(".toml") || relative.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Err(io::Error::other("运行模块路径无效"));
    }
    Ok(relative)
}

// 夹具从索引读取物理路径。移动测试声明不应迫使开发宿主和浏览器测试改用另一套目录。
pub(super) fn install(resources: &Path) -> io::Result<BTreeMap<String, PathBuf>> {
    let destination = resources.join("Runtime");
    fs::create_dir_all(&destination)?;
    let runtime = Path::new(env!("CARGO_MANIFEST_DIR")).join("resource/Runtime");
    let index = fs::read(runtime.join("sources.toml"))?;
    let manifest: toml::Table = toml::from_slice(&index).map_err(io::Error::other)?;
    let modules = manifest.get("modules").and_then(toml::Value::as_table).ok_or_else(|| io::Error::other("缺少运行索引"))?;
    let mut paths = BTreeMap::new();
    for (key, value) in modules {
        let relative = module_path(value)?;
        let target = copy_declaration(&runtime, &destination, relative)?;
        paths.insert(key.to_owned(), target);
    }
    // 完整安装还需随包的验证策略，开发声明仍从同一索引投影。
    if let Some(distribution) = manifest.get("distribution") {
        copy_declaration(&runtime, &destination, module_path(distribution)?)?;
    }
    fs::write(destination.join("sources.toml"), index)?;
    Ok(paths)
}

// 拒绝资源仓中的文件和目录链接，隔离夹具只复制真实声明。
fn copy_declaration(runtime: &Path, destination: &Path, relative: &str) -> io::Result<PathBuf> {
    let source = runtime.join(relative);
    let target = destination.join(relative);
    if source.canonicalize()? != source || !source.is_file() {
        return Err(io::Error::other("运行模块必须是普通文件"));
    }
    fs::create_dir_all(target.parent().ok_or_else(|| io::Error::other("缺少模块父目录"))?)?;
    fs::copy(source, &target)?;
    Ok(target)
}
