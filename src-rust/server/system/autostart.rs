//! 登录项归桌面用户所有。只有安装包装器或便携包的公开入口能够管理本应用的条目。
use crate::server::filesystem::{write_at, write_new_at};
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, Read, Write},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const NAME: &str = "ssmt4-linux-launcher.desktop";
const OWNER: &str = "X-SSMT4-Managed=true";
const INSTALLED: &str = "X-SSMT4-Installed=true";

// Exec 的引号转义先于 desktop 字符串转义，百分号必须保持为字面量。
fn quote(text: &str) -> String {
    let mut quoted = String::new();
    for ch in text.chars() {
        if matches!(ch, '"' | '\x60' | '$' | '\\') {
            quoted.push('\\');
        }
        if ch == '%' {
            quoted.push('%');
        }
        quoted.push(ch);
    }
    quoted.replace('\\', "\\\\")
}

fn entry(binary: &Path, enabled: bool) -> io::Result<String> {
    // 一条 Exec 仅允许一个可表示的绝对路径，不能让文件名引入其他桌面项。
    let text = binary
        .to_str()
        .filter(|s| binary.is_absolute() && !s.contains(['\r', '\n', '\0']))
        .ok_or_else(|| io::Error::other("应用路径无法写入桌面启动项"))?;
    let encoded = quote(text);
    // 包装器自行定位资源，不能将临时挂载点写入 Path 或 Icon。
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=SSMT4-Linux\n{OWNER}\nExec=/usr/bin/env -- \"{encoded}\"\n{INSTALLED}\nTerminal=false\nHidden={}\n",
        !enabled
    ))
}

fn launcher() -> io::Result<Option<PathBuf>> {
    if env::var_os("SSMT4_DESKTOP_PORT").is_some_and(|v| !v.is_empty())
        || env::var("FLATPAK_ID").as_deref() == Ok("io.github.SSMT4Linux.SSMT4")
    {
        return Ok(None);
    }
    if let Some(bin) = env::var_os("SSMT4_INSTALLED_LAUNCHER").filter(|s| !s.is_empty()) {
        return Ok(Some(PathBuf::from(bin)));
    }
    // 独立便携包不需要安装标记；源码宿主与 Cargo 产物不能作为登录入口。
    let portable = env::current_dir()?.join("SSMT4-Linux");
    Ok(super::optional(&portable, portable.metadata())?.filter(fs::Metadata::is_file).map(|_| portable))
}

fn directory() -> io::Result<PathBuf> {
    // 相对 XDG 配置路径无效，按规范回退到当前 HOME。
    if let Some(base) = env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).filter(|p| p.is_absolute()) {
        return Ok(base.join("autostart"));
    }
    let home = env::home_dir().filter(|p| p.is_absolute()).ok_or_else(|| io::Error::other("HOME 必须是绝对目录"))?;
    Ok(home.join(".config/autostart"))
}

#[derive(Debug, PartialEq)]
enum Entry {
    Absent,
    Foreign,
    Owned { enabled: bool, installed: bool },
}

fn read_entry(path: &Path) -> io::Result<Entry> {
    let Some(meta) = super::optional(path, path.symlink_metadata())? else { return Ok(Entry::Absent) };
    if !meta.is_file() {
        return Ok(Entry::Foreign);
    }
    // 不跟随读取期间替换的末级链接，管道不能阻塞桌面启动。
    let file = File::options().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Ok(Entry::Foreign);
    }
    // 遇到体积远超桌面项的同名文件时保留原件。
    let mut text = String::new();
    file.take(1024 * 1024 + 1).read_to_string(&mut text)?;
    if text.len() > 1024 * 1024 || !text.lines().any(|line| line == OWNER) {
        return Ok(Entry::Foreign);
    }
    // 系统设置可以通过两种键停用。GNOME 的显式停用优先于文件中的默认启用值。
    let enabled = !text.lines().any(|line| matches!(line.trim_end(), "Hidden=true" | "X-GNOME-Autostart-enabled=false"));
    let installed = text.lines().any(|line| line == INSTALLED);
    Ok(Entry::Owned { enabled, installed })
}

fn store(directory: &Path, binary: &Path, state: (bool, bool)) -> io::Result<()> {
    let (enabled, initial) = state;
    let bytes = entry(binary, enabled)?;
    // 关闭时即使原镜像已不可执行，也要用 Hidden 屏蔽同名系统项。
    if enabled {
        super::dependencies::check_executable(binary)?;
    }
    fs::DirBuilder::new().recursive(true).mode(0o700).create(directory)?;
    let parent = File::open(directory)?;
    let write = |file: &mut File| file.write_all(bytes.as_bytes());
    // 首次登记使用无覆盖发布，避免覆盖检查后新建的用户文件。
    if initial { write_new_at(&parent, NAME.as_ref(), write) } else { write_at(&parent, NAME.as_ref(), write) }
}

fn update(dir: &Path, binary: &Path, change: Option<bool>) -> io::Result<Value> {
    let current = read_entry(&dir.join(NAME))?;
    let (active, installed) = match current {
        Entry::Absent => (false, false),
        Entry::Foreign => return Ok(Value::Null),
        Entry::Owned { enabled, installed } => (enabled, installed),
    };
    let next = change.unwrap_or(active);
    // 旧条目只有处于启用状态才迁移，未启用时查询不能创建文件。
    if next != active || (next && !installed) {
        store(dir, binary, (next, current == Entry::Absent))?;
    }
    Ok(json!(next))
}

pub fn ui_autostart(args: &[OsString], out: impl Write) -> io::Result<()> {
    // 配置位置、启动器和打包方式均取自宿主，不接受窗口提供的路径。
    let change = match args {
        [] => None,
        [action] if action == "enable" => Some(true),
        [action] if action == "disable" => Some(false),
        _ => return Err(io::Error::other("登录项操作无效")),
    };
    let Some(binary) = launcher()? else {
        // 不支持登录项时连已存在的同名文件也不读取。
        let unavailable = json!({"error":"此运行方式不支持登录自启","errorCode":"AUTOSTART_UNAVAILABLE"});
        return Ok(serde_json::to_writer(out, &unavailable)?);
    };
    let value = update(&directory()?, &binary, change)?;
    Ok(serde_json::to_writer(out, &value)?)
}
