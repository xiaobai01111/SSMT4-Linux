//! 原版插件的引擎配置和 ReShade 检查。预览只取证，挂载时重新取得文件身份。
mod config;
mod manual;
use super::*;
use crate::server::migoto::Protocol;
use rustix::fs::{AtFlags, CWD, accessat};
use std::{fs::File, io::Read, os::unix::fs::OpenOptionsExt};

// 以非阻塞方式打开，不让管道或末级链接成为配置来源。
pub(super) fn regular(file: &Path) -> io::Result<File> {
    let handle = File::options().read(true).custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW).open(file)?;
    if !handle.metadata()?.is_file() {
        return Err(error("需要普通文件。"));
    }
    Ok(handle)
}

// 日志只取前段，配置和模块要求在长度预算内完整读取。
pub(super) fn header(file: &Path, limit: u64, complete: bool) -> io::Result<(Vec<u8>, fs::Metadata)> {
    let handle = regular(file)?;
    let info = handle.metadata()?;
    let mut bytes = vec![];
    handle.take(limit).read_to_end(&mut bytes)?;
    if complete && bytes.len() as u64 != info.len() {
        return Err(error("读取配置或组件时超过长度限制。"));
    }
    Ok((bytes, info))
}

fn client(input: &Value) -> io::Result<PathBuf> {
    let session = &input["session"];
    let body = path(&input["executable"]).parent().ok_or_else(invalid)?;
    if !migoto::valid_renderer_argument(session["argument"].as_str().unwrap_or_default()) {
        return Err(error("原版 WWMI-DX12 需要有效的单个渲染参数。"));
    }
    // 随包声明限定配置根的层数，活动映射只能进一步核对相对位置。
    let client = body.ancestors().nth(migoto::registry::layout()?.client_depth).ok_or_else(invalid)?;
    let base = path(&input["gameDir"]).canonicalize()?;
    let relative = client.strip_prefix(base).map_err(|_| invalid())?;
    if client == Path::new("/") || client == Path::new("/tmp") || body.canonicalize()? != body {
        return Err(invalid());
    }
    // 旧资源明确投影 null，缺失键代表快照不完整，不能代替旧资源。
    let declared = session.get("clientRoot").ok_or_else(|| error("WWMI-DX12 缺少 client_root 声明。"))?;
    if !declared.is_null() && (relative.as_os_str().is_empty() || relative.to_str() != declared.as_str()) {
        return Err(error("WWMI-DX12 的 client_root 与登记入口的插件布局不符。"));
    }
    Ok(client.to_owned())
}

fn invalid() -> io::Error {
    error("无法在已登记的游戏目录内隔离 Engine.ini。")
}

// 允许首次启动前不存在的配置目录，权限错误仍需原样报告。
fn listing(parent: &Path) -> io::Result<Option<fs::ReadDir>> {
    match fs::read_dir(parent) {
        Ok(entries) => Ok(Some(entries)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn component(parent: &Path, key: &str) -> io::Result<PathBuf> {
    let wanted = parent.join(key);
    let listing = match listing(parent)? {
        None => return Ok(wanted),
        Some(entries) => entries,
    };
    // 逐段保留原始拼写，拒绝会在 Wine 中相互遮蔽的目录项。
    let mut found = None;
    for item in listing {
        let item = item?;
        if !item.file_name().eq_ignore_ascii_case(key) {
            continue;
        }
        if found.is_some() {
            return Err(error(&format!("游戏配置路径有大小写冲突：{}", wanted.display())));
        }
        if item.file_type()?.is_symlink() {
            return Err(error(&format!("游戏配置路径含链接：{}", item.path().display())));
        }
        found = Some(item.path());
    }
    Ok(found.unwrap_or(wanted))
}

fn engine(root: &Path) -> io::Result<Value> {
    let info = root.symlink_metadata()?;
    if !info.is_dir() || root.canonicalize()? != root {
        return Err(error(&format!("游戏配置路径含链接：{}", root.display())));
    }
    // 仅允许读取真实配置。文件尚不存在时，暂存器会创建私有空文件。
    let mut file = root.to_owned();
    for part in migoto::registry::layout()?.engine_config.split('/') {
        file = component(&file, part)?;
    }
    // 挂载前再核对目录设备号和 inode，避免打开替换后的游戏。
    let identity = format!("{}:{}", info.dev(), info.ino());
    // 硬链接与符号链接都不能充当任务独占的配置。
    match regular(&file) {
        Ok(handle) if handle.metadata()?.nlink() == 1 => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(error(&format!("EACCES：无法读取 {}", file.display()))),
        _ => return Err(error(&format!("游戏 Engine.ini 不是普通文件或含硬链接：{}", file.display()))),
    }
    Ok(json!({"path":file,"identity":identity}))
}

// 预设只读且限制在 8 MiB 内，实际写回仅限副本。
fn preset(file: &Path) -> io::Result<()> {
    if file.as_os_str().is_empty() {
        return Ok(());
    }
    let ok = regular(file).and_then(|handle| handle.metadata()).is_ok_and(|m| (1..=8 * 1024 * 1024).contains(&m.len()));
    if !migoto::valid_tool_path(&file.to_string_lossy()) || !ok || !file.extension().is_some_and(|s| s.eq_ignore_ascii_case("ini")) {
        return Err(error("无法读取 ReShade 预设，请选择不超过 8 MiB 的普通 INI 文件。"));
    }
    Ok(())
}

fn settings(options: &Value) -> io::Result<migoto::tool_settings::Paths<'_>> {
    let inputs = migoto::tool_settings::paths(options)?;
    // 自定义目录只验证已存在的访问权限，不能因预览而创建文件或文件夹。
    for directory in &inputs.directories {
        let folder = directory.path;
        let mode = if directory.writable { Access::WRITE_OK } else { Access::READ_OK };
        if !migoto::valid_tool_path(&folder.to_string_lossy())
            || !folder.is_dir()
            || accessat(CWD, folder, mode | Access::EXEC_OK, AtFlags::EACCESS).is_err()
        {
            return Err(error(&format!("请检查 ReShade {}目录是否存在且可用。", directory.subject)));
        }
    }
    preset(inputs.source)?;
    Ok(inputs)
}

fn addon_mode(input: &Value) -> io::Result<MigotoMode> {
    let selected = input.get("mode");
    match selected {
        Some(value) => Ok(serde_json::from_value(value.clone())?),
        None => MigotoMode::for_protocol(Protocol::Addon),
    }
}

// 托管版只占用入口旁的两个名称，旧日志允许保留。
fn managed(input: &Value, pin: &Value) -> io::Result<Value> {
    let mode = addon_mode(input)?;
    let layout = mode.definition().addon()?;
    let body = path(&input["executable"]).parent().ok_or_else(invalid)?;
    for entry in fs::read_dir(body)? {
        let name = entry?.file_name();
        if name.eq_ignore_ascii_case(&layout.host_library) || name.eq_ignore_ascii_case(&layout.host_config) {
            return Err(error(&format!("游戏本体旁存在 {}，托管 ReShade 会话不会覆盖该文件或目录。", name.to_string_lossy())));
        }
    }
    // 无需运行游戏生成日志，受管依赖以清单中的实际文件摘要为准。
    let request = json!({"source":pin["path"],"sha256":pin["runtimeSha256"], "mode":mode});
    runtime_files::query("reshade", &request)?;
    settings(&pin["settings"])?;
    Ok(pin["version"].clone())
}

// 手动和托管两条链都必须先确认插件配置的实际写入位置。
fn verify(input: &Value) -> io::Result<Value> {
    let root = client(input)?;
    engine(&root)?;
    let version = match input.get("managed").filter(|v| v.is_object()) {
        None => manual::host(input)?["version"].clone(),
        Some(pin) => managed(input, pin)?,
    };
    Ok(json!({"client":root,"version":version}))
}

pub(super) fn bind(original: &mut Value, (result, target): (&Value, &Value), (session, mode): (&Value, MigotoMode)) -> io::Result<()> {
    let files = &result["files"];
    let base = &result["env"][&super::super::environment::bridge()?.addon];
    // 只读取已合成环境中的最终设置，不允许用户覆盖托管插件目录。
    if original["reshade"].is_null() {
        original["baseOverride"] = base.clone();
    }
    // 只交付该游戏的主程序、冻结的前缀和所选工具配置。
    let input = json!({"executable":files["executable"],"prefix":files["prefix"],"gameDir":target["gameDir"],"session":session,
        "managed":original["reshade"],"baseOverride":original["baseOverride"],"mode":mode});
    let checked = verify(&input)?;
    original["client"] = checked["client"].clone();
    Ok(())
}

// 准备期间按需重新验证各个文件，不直接授权任何写入。
pub(super) fn inspect(op: &str, input: &Value) -> io::Result<Value> {
    match op {
        "reshade-host" => manual::host(input),
        "reshade-verify" => verify(input),
        "reshade-settings" => config::managed(input),
        "engine-ini" => engine(path(&input["client"])),
        _ => config::materialize(op, input),
    }
}
