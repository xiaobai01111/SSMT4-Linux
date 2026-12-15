//! 原版插件只在本次视图内发布。既有手动 ReShade 和托管版本使用相同的主程序及配置隔离。
use super::*;
use crate::server::{filesystem::open_existing, migoto::artifacts, task_cache};
use base64::prelude::*;
use std::os::unix::fs::symlink;

fn engine((client, root): (&Path, &Path), stage: &mut Value, layout: (&Path, &str)) -> io::Result<()> {
    let checked = reshade::inspect("engine-ini", &json!({"client":client}))?;
    let file = path(&checked["path"]);
    let relative = file.strip_prefix(client).map_err(|_| invalid())?;
    // 先创建挂载占位，原件不存在时仅允许插件看到独立空文件。
    let slot = root.join("runtime").join(relative);
    fs::create_dir_all(slot.parent().ok_or_else(invalid)?)?;
    write(&slot, &[], 0o600)?;
    let (state, engine_state) = layout;
    fs::create_dir(state)?;
    // 写入原件的所有变化都应由命名空间映射到下方私有副本。
    let mut output = File::options().write(true).create_new(true).mode(0o600).open(state.join(engine_state))?;
    // 实际复制前重新核对同一文件描述符，拒绝预检之后新增的硬链接。
    match reshade::regular(file) {
        Ok(mut input) if input.metadata()?.nlink() == 1 => {
            io::copy(&mut input, &mut output)?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Err(error("无法隔离游戏 Engine.ini，必须是独立普通文件。")),
    }
    stage["engineIni"] = json!(relative);
    stage["clientIdentity"] = checked["identity"].clone();
    Ok(())
}

fn runtime(dx12: &Value, (root, state): (&Path, &Path), (stage, mode): (&mut Value, MigotoMode)) -> io::Result<PathBuf> {
    let body = path(&dx12["body"]);
    let client = path(&dx12["original"]["client"]);
    // 按资源声明向上定位配置根。只在私有树内重建实际相对路径。
    if !body.is_absolute() || body.ancestors().nth(migoto::registry::layout()?.client_depth) != Some(client) || body.canonicalize()? != body
    {
        return Err(error("WWMI-DX12 本体路径已变化。"));
    }
    let runtime = root.join("runtime").join(body.strip_prefix(client).map_err(|_| invalid())?);
    fs::create_dir_all(&runtime)?;
    engine((client, root), stage, (state, &mode.definition().addon()?.engine_state))?;
    // 两个日志槽位在挂载时互相绑定，避免覆盖入口旁的历史日志。
    for directory in [&runtime, state] {
        write(&directory.join(&artifacts::session()?.log), &[], 0o600)?;
    }
    Ok(runtime)
}

// 自定义插件路径仅合并到私有目录。原始配置保留给挂载脚本执行最后的逐字节比对。
fn addon_config(root: &Path, host: &Value, mode: MigotoMode) -> io::Result<Value> {
    let ini = reshade::inspect("addon-ini", &json!({"root":root,"host":host,"mode":mode}))?;
    for (key, name) in [("original", "reshade-input.ini"), ("updated", "reshade-session.ini")] {
        let bytes = BASE64_STANDARD.decode(text(&ini[key])?).map_err(|_| invalid())?;
        write(&root.join(name), &bytes, 0o400)?;
    }
    Ok(json!({"directory":host["directory"],"iniPath":ini["path"]}))
}

fn manual(plan: &Value, (root, runtime): (&Path, &Path), (stage, mode): (&mut Value, MigotoMode)) -> io::Result<PathBuf> {
    let files = &plan["files"];
    let dx12 = &plan["dx12"];
    let input =
        json!({"executable":files["executable"],"prefix":files["prefix"],"baseOverride":dx12["original"]["baseOverride"],"mode":mode});
    let host = reshade::inspect("reshade-host", &input)?;
    let folder = path(&host["directory"]);
    let body = path(&dx12["body"]);
    if folder == body {
        return Ok(runtime.to_owned());
    }
    // 不得将父目录挂入自己的子树。也不能遮蔽用户已有的同名插件。
    if body.starts_with(folder) || root.starts_with(folder) {
        return Err(error("ReShade 插件目录不能是游戏或会话的上级目录。"));
    }
    for item in fs::read_dir(folder)? {
        if item?.file_name().eq_ignore_ascii_case(artifacts::addon_files()?[0]) {
            return Err(error("ReShade 插件目录中已有 WWMI-DX12，本次不会覆盖。"));
        }
    }
    for name in ["addon-added", "addon-base", "addon-view"] {
        fs::create_dir(root.join(name))?;
    }
    stage["addon"] = addon_config(root, &host, mode)?;
    Ok(root.join("addon-added"))
}

fn managed(pin: &Value, (base, runtime): (&Path, &Path), mode: MigotoMode) -> io::Result<PathBuf> {
    let layout = mode.definition().addon()?;
    // ReShade 的运行库摘要不同于安装器或压缩包摘要。
    let library = json!({"source":pin["path"],"sha256":pin["runtimeSha256"],"mode":mode});
    runtime_files::stage("reshade", &library, runtime)?;
    fs::create_dir(base.join(&layout.cache))?;
    let config = reshade::inspect("reshade-settings", &json!({"settings":pin["settings"],"base":base,"mode":mode}))?;
    let preset = migoto::tool_settings::paths(&pin["settings"])?.source;
    // 配置引用固定副本，不把原始预设交给 ReShade 写入。
    if !preset.as_os_str().is_empty() {
        let (bytes, _) = reshade::header(preset, 8 * 1024 * 1024, true).map_err(|_| error("无法读取 ReShade 预设。"))?;
        if bytes.is_empty() {
            return Err(error("无法读取 ReShade 预设。"));
        }
        write(&base.join(path(&config["preset"])), &bytes, 0o600)?;
    }
    write(&runtime.join(&layout.host_config), text(&config["entry"])?, 0o600)?;
    write(&base.join(&layout.host_config), text(&config["content"])?, 0o600)?;
    Ok(base.to_owned())
}

fn workspace(dx12: &Value, work: &Path, mode: MigotoMode) -> io::Result<PathBuf> {
    let core = &dx12["original"]["core"];
    // 用当前任务编号重新解析 Mod 位置，不能由调用方指定可写目录。
    let lookup = json!({"dataDir":dx12["dataDir"],"taskId":dx12["taskId"],"wwmiCoreDirectory":core["root"],"mode":mode});
    if runtime_files::query("core", &lookup)? != *core {
        return Err(error("WWMI-DX12 任务工作区已变化。"));
    }
    let package = path(&core["root"]);
    fs::create_dir(work)?;
    let layout = mode.definition().addon()?;
    symlink(package.join(&layout.core_config), work.join(&layout.core_config))?;
    symlink(package.join(&layout.core), work.join(&layout.core))?;
    // 真实任务在取得租约时已经准备两个工作区。只在会话目录创建插件使用的入口。
    symlink(path(&core["mods"]), work.join(&layout.mods))?;
    symlink(path(&core["shaders"]), work.join(&layout.shaders))?;
    let folder = path(&core["mods"]).parent().ok_or_else(invalid)?;
    Ok(folder.join(".cache").join(&artifacts::session()?.cache))
}

pub(super) fn cache(stage: &Value) -> io::Result<()> {
    let Some(dir) = stage["cache"].as_str().map(Path::new) else { return Ok(()) };
    let root = dir.ancestors().nth(2).ok_or_else(invalid)?;
    // 实际挂载时唯一允许写回的持久目录。非真实会话的暂存测试不创建此目录。
    let parent = open_existing(root)?;
    let cache = task_cache::child(&parent, ".cache".as_ref())?;
    task_cache::child(&cache, artifacts::session()?.cache.as_ref())?;
    Ok(())
}

fn addon_ini(source: &Path, workspace: &Path, mode: MigotoMode) -> io::Result<Vec<u8>> {
    let invalid = || error("WWMI-DX12 原版插件包不完整或与登记的 SHA-256 不符。");
    let data = fs::read(source.join(artifacts::addon_files()?[1]))?;
    // 不用替换字符修补截断的 UTF-16，保留模板的 BOM 和换行。
    let (units, rest) = data.as_chunks::<2>();
    if !rest.is_empty() {
        return Err(invalid());
    }
    let seed = char::decode_utf16(units.iter().copied().map(u16::from_le_bytes)).collect::<Result<String, _>>().map_err(|_| invalid())?;
    let ini = reshade::inspect("wwmi-ini", &json!({"seed":seed,"workspace":workspace,"mode":mode}))?;
    let content = ini.as_str().ok_or_else(invalid)?;
    Ok(content.encode_utf16().flat_map(u16::to_le_bytes).collect())
}

pub(super) fn prepare(plan: &Value, (root, stage): (&Path, &mut Value), mode: MigotoMode) -> io::Result<()> {
    let dx12 = &plan["dx12"];
    let original = &dx12["original"];
    let layout = mode.definition().addon()?;
    let state = root.join(&layout.state);
    let runtime = runtime(dx12, (root, &state), (stage, mode))?;
    let addons = match original.get("reshade") {
        Some(pin) => managed(pin, (&state, &runtime), mode)?,
        None => manual(plan, (root, &runtime), (stage, mode))?,
    };
    let pkg = &original["pkg"];
    let release = root.join("release");
    fs::create_dir(&release)?;
    // 只发布摘要覆盖的成员，不复制同目录的安装器或辅助脚本。
    runtime_files::stage("addon", &json!({"source":pkg["root"],"sha256":pkg["runtimeSha256"]}), &release)?;
    let work = root.join(&layout.workspace);
    stage["cache"] = json!(workspace(dx12, &work, mode)?);
    let [plugin, _, folder] = artifacts::addon_files()?;
    fs::rename(release.join(folder), runtime.join(folder))?;
    // 插件目录及其缓存视图先留空，真正可写的缓存只在挂载时绑定。
    fs::create_dir(root.join("plugin-cache"))?;
    fs::create_dir_all(runtime.join(folder).join(&layout.cache))?;
    let ini = addon_ini(&release, &work, mode)?;
    write(&runtime.join(&artifacts::session()?.config), &ini, 0o600)?;
    // 最后交付插件程序，失败时由临时目录所有者回收整份视图。
    fs::rename(release.join(plugin), addons.join(plugin))?;
    Ok(())
}
