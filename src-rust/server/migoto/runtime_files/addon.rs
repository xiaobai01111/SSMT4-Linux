//! 仅验收插件协议约定的文件树。安装包中并存的脚本不会进入游戏视图。
use super::*;
use crate::server::{download::hash_span, filesystem::open_existing, migoto::ownership};
use std::fs;

fn damaged() -> io::Error {
    invalid("WWMI-DX12 原版插件包不完整或与登记的 SHA-256 不符。")
}

// 插件根目录只取两个固定成员，数据目录则按版本内容递归枚举。
fn names(root: &Path) -> io::Result<Vec<String>> {
    let [plugin, seed, folder] = super::artifacts::addon_files()?;
    let mut names = vec![plugin.into(), seed.into()];
    let data = open_existing(&root.join(folder))?;
    // 提取和部署使用相同的层数和条目上限，避免离线缓存被扩充后绕过预算。
    ownership::walk(&data, |path, held| {
        if names.len() >= archive::ENTRY_LIMIT || path.split('/').count() >= archive::PATH_DEPTH {
            return Err(damaged());
        }
        if !compatible(path) {
            return Err(damaged());
        }
        let meta = held.metadata()?;
        if meta.is_dir() {
            return Ok(true);
        }
        if !meta.is_file() {
            return Err(damaged());
        }
        names.push(format!("{folder}/{path}"));
        Ok(false)
    })?;
    names.sort();
    Ok(names)
}

// 只允许可无损用于上游树摘要和 Windows 文件名的字符。
fn compatible(path: &str) -> bool {
    path.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"/_.+-".contains(&byte))
}

fn collect(root: &Path, expected: &Value) -> io::Result<Value> {
    let mut remaining = archive::UNPACKED_LIMIT;
    let mut files = Vec::new();
    let mut hash = Sha256::new();
    for name in names(root)? {
        let source = root.join(&name);
        // 读取当前打开的真实普通文件，包括包中允许的零字节占位项。
        let file = regular(&source, ResolveFlags::NO_SYMLINKS)?;
        let size = file.metadata()?.len();
        remaining = remaining.checked_sub(size).ok_or_else(damaged)?;
        let digest = crate::checksum::hex(hash_span(&file, 0..size, &|| false)?);
        if file.metadata()?.len() != size {
            return Err(damaged());
        }
        // 文件名与单项摘要一同参与上游定义的排序树摘要。
        hash.update(format!("{name}\0{digest}\n"));
        files.push(Member { path: source, target: name, size, sha256: digest });
    }
    // 完整目录树通过后才交付可暂存的成员，不能逐个批准部分文件。
    let digest = crate::checksum::hex(hash.finalize());
    if expected != &digest {
        return Err(damaged());
    }
    Ok(json!({"digest":digest,"files":files}))
}

pub(super) fn members(root: &Path, expected: &Value) -> io::Result<Value> {
    collect(root, expected).map_err(|_| damaged())
}

// 实际启动和只读检查共用任务布局，插件不可接受外部选取的 Mod 目录。
fn workspace(paths: &Value) -> io::Result<()> {
    let game = path(&paths["game"]);
    let mods = path(&paths["mods"]);
    let disabled = path(&paths["disabledMods"]);
    let shaders = path(&paths["shaders"]);
    open_existing(game).map_err(|_| invalid("WWMI 的任务资源目录不可用。"))?;
    // 禁用仓同样可被加载器触达。预检允许目录缺失，但拒绝已存在的链接。
    for dir in [game.join("Mod").as_path(), mods.parent().expect("工作区路径"), mods, disabled, shaders] {
        match fs::symlink_metadata(dir) {
            Ok(meta) if meta.is_dir() => (),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(invalid("WWMI 的 Mod 或 ShaderFixes 路径不是普通目录。")),
        }
    }
    Ok(())
}

pub(super) fn core(input: &Value, mode: MigotoMode) -> io::Result<Value> {
    let root = path(&input["wwmiCoreDirectory"]);
    let layout = mode.definition().addon()?;
    let ini = fs::symlink_metadata(root.join(&layout.core_config));
    // 原版插件的配置和核心必须来自同一套资源，不能借其它导入器的 DX11 部署。
    if !root.is_absolute()
        || open_existing(&root.join(&layout.core).join(&layout.core_member)).is_err()
        || !ini.is_ok_and(|meta| meta.is_file())
    {
        return Err(invalid(format!("请部署包含 {} 和 {}/{} 的插件核心。", layout.core_config, layout.core, layout.core_member)));
    }
    let paths = super::layout(input, mode.workspace())?;
    workspace(&paths)?;
    Ok(json!({"root":root,"mods":paths["mods"],"shaders":paths["shaders"]}))
}
