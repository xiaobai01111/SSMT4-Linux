//! 手动安装只信任本次登记的入口、实际代理文件和对应的加载日志。
use super::*;
use crate::server::game_launch::runtime::graphics;
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

const MISSING: &str = "需要为此游戏启用支持插件的 64 位 ReShade 6.8.0 或更高版本，并普通启动一次以生成 ReShade.log。";
const DISABLED: &str = "原版 WWMI-DX12 已在 ReShade 中禁用。";
const NO_CONFIG: &str = "请先在该游戏的 ReShade 中保存插件目录，再重新检测。";

fn missing() -> io::Error {
    error(MISSING)
}

// 配置必须区分缺失与存在，外部插件目录需要非空原件作为绑定点。
pub(super) struct Config {
    fields: BTreeMap<String, (usize, String)>,
    text: String,
    pub(super) bytes: Vec<u8>,
}

impl Config {
    pub(super) fn read_from(file: &Path) -> io::Result<Self> {
        // 只有缺少文件时才回退到默认配置，读取失败不能当成空文件。
        let bytes = match header(file, 1024 * 1024, true) {
            Ok((bytes, _)) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => vec![],
            Err(e) => return Err(e),
        };
        // 只提取宿主路径和插件开关，写入私有视图时还需重新检查源文件。
        let text = match bytes.as_slice() {
            [255, 254, data @ ..] => {
                String::from_utf16_lossy(&data.as_chunks::<2>().0.iter().copied().map(u16::from_le_bytes).collect::<Vec<_>>())
            }
            _ => String::from_utf8_lossy(&bytes).into_owned(),
        };
        let text = text.strip_prefix('\u{feff}').unwrap_or(&text).to_owned();
        Ok(Self { fields: Self::fields(&text), text, bytes })
    }

    fn fields(text: &str) -> BTreeMap<String, (usize, String)> {
        let mut result = BTreeMap::new();
        // ReShade 按节和键的最后一次赋值查找路径。
        let mut section = String::new();
        for (index, line) in text.lines().map(str::trim).enumerate() {
            if let Some(group) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
                section = group.to_ascii_lowercase();
            } else if let Some((key, value)) = line.split_once('=') {
                result.insert(format!("{section}.{}", key.trim().to_ascii_lowercase()), (index, value.trim().to_string()));
            }
        }
        result
    }

    pub(super) fn with_directory(&self, dir: &str) -> Vec<u8> {
        let mut lines = self.text.split('\n').map(|line| line.trim_end_matches('\r')).collect::<Vec<_>>();
        let field = format!("AddonPath={dir}");
        if let Some((row, _)) = self.fields.get("addon.addonpath") {
            lines[*row] = &field;
        } else {
            lines.extend(["[ADDON]", &field]);
        }
        let updated = lines.join("\r\n");
        // 只替换最后一项。UTF-16 的会话副本必须保留 BOM 和字节序。
        if self.bytes.starts_with(&[255, 254]) {
            return std::iter::once(0xfeff).chain(updated.encode_utf16()).flat_map(u16::to_le_bytes).collect();
        }
        updated.into_bytes()
    }

    pub(super) fn setting(&self, key: &str) -> Option<&str> {
        let value = self.fields.get(key)?;
        Some(value.1.as_str())
    }
}

// 只接受带盘符的绝对路径，不能在宿主工作目录内尝试相对查找。
fn dos_file(value: &str, prefix: &Path) -> io::Result<PathBuf> {
    let bytes = value.as_bytes();
    if !bytes.first().is_some_and(u8::is_ascii_alphabetic) || bytes.get(1) != Some(&b':') || !matches!(bytes.get(2), Some(b'/' | b'\\')) {
        return Err(missing());
    }
    // 日志中的盘符只按同一前缀解析。Z 盘映射到 Linux 根。
    let drive = bytes[0].to_ascii_lowercase() as char;
    let root = if drive == 'z' { PathBuf::from("/") } else { prefix.join("dosdevices").join(format!("{drive}:")) };
    let tail = value[3..].replace('\\', "/");
    root.join(tail.trim_start_matches('/')).canonicalize()
}

// 相对插件路径沿用 ReShade 自身的配置根。
fn resolve(value: Option<&str>, base: &Path, prefix: &Path) -> io::Result<PathBuf> {
    let Some(value) = value.filter(|s| !s.is_empty()) else { return Ok(base.to_owned()) };
    if value.as_bytes().get(1) == Some(&b':') {
        return dos_file(value, prefix);
    }
    base.join(value.replace('\\', "/")).canonicalize()
}

fn verify_library(dll: &Path, (body, log): (&Path, &fs::Metadata), name: &str) -> io::Result<()> {
    if dll.parent() != Some(body) || !dll.file_name().is_some_and(|s| s.eq_ignore_ascii_case(name)) || !graphics::pe64(dll)? {
        return Err(missing());
    }
    let (data, info) = header(dll, 32 * 1024 * 1024, true)?;
    // 只检查能力标志，不加载 DLL。旧日志不能证明随后替换的库已成功加载。
    let contains = |s: &[u8]| data.windows(s.len()).any(|chunk| chunk == s);
    if info.modified()? > log.modified()?
        || !contains(b"Failed to load add-on from '%s' with error code %lu!")
        || contains(b"because this build of ReShade has only limited add-on functionality.")
    {
        return Err(missing());
    }
    Ok(())
}

// 完整插件支持依赖至少 6.8 版，构建号不参与比较。
fn supported(version: &str, minimum: [u32; 2]) -> bool {
    let mut parts = version.split('.').filter_map(|s| s.parse::<u32>().ok());
    parts.next().zip(parts.next()).is_some_and(|(major, minor)| [major, minor] >= minimum)
}

fn verified_version(app: &Path, (prefix, base): (&Path, &Path), mode: MigotoMode) -> io::Result<String> {
    // 同一条初始化记录必须同时提供版本、架构和两个文件路径。
    static INIT: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)Initializing crosire's ReShade version '([0-9]+\.[0-9]+(?:\.[0-9]+)*)' \(64-bit\) loaded from '(.+?)' into '(.+?)' \(0x",
        )
        .expect("ReShade 加载记录")
    });
    let layout = mode.definition().addon()?;
    let (bytes, info) = header(&base.join(&layout.host_log), 512 * 1024, false)?;
    let log = String::from_utf8_lossy(&bytes);
    let matched = INIT.captures(&log).ok_or_else(missing)?;
    if !supported(&matched[1], layout.minimum_version) || !log.contains("Searching for add-ons (*.addon, *.addon64) in ") {
        return Err(missing());
    }
    // 相同文件名不能替代确切的游戏路径证据。
    if dos_file(&matched[3], prefix)? != app {
        return Err(missing());
    }
    verify_library(&dos_file(&matched[2], prefix)?, (app.parent().ok_or_else(missing)?, &info), &layout.host_library)?;
    Ok(matched[1].to_owned())
}

// 兼容手动安装时保留的多个历史插件名称。
fn check_enabled(cfg: &Config) -> io::Result<()> {
    let disabled = cfg.setting("addon.disabledaddons").unwrap_or_default().to_ascii_lowercase();
    if migoto::artifacts::session()?.disabled.iter().any(|alias| disabled.contains(alias)) {
        return Err(error(DISABLED));
    }
    Ok(())
}

fn inspect(input: &Value) -> io::Result<Value> {
    let app = path(&input["executable"]);
    let prefix = path(&input["prefix"]);
    let body = app.parent().ok_or_else(missing)?;
    let mode = addon_mode(input)?;
    let config = &mode.definition().addon()?.host_config;
    let local = Config::read_from(&body.join(config))?;
    // 已保存的 BasePath 优先于本次显式的环境变量。
    let selected = local.setting("install.basepath").filter(|s| !s.is_empty()).or_else(|| input["baseOverride"].as_str());
    let base = resolve(selected, body, prefix)?;
    let cfg = if base == body { local } else { Config::read_from(&base.join(config))? };
    check_enabled(&cfg)?;
    let version = verified_version(app, (prefix, &base), mode)?;
    let addon = cfg.setting("addon.addonpath");
    let directory = resolve(addon, &base, prefix)?;
    if !directory.is_dir() {
        return Err(missing());
    }
    // 外部插件目录必须有现存设置作为私有绑定位置。
    if directory != body && cfg.bytes.is_empty() {
        return Err(error(NO_CONFIG));
    }
    Ok(json!({"version":version,"base":base,"directory":directory,"addonSetting":addon}))
}

// 仅将可操作的业务错误交给前端，其他读取错误统一提示重新生成日志。
pub(super) fn host(input: &Value) -> io::Result<Value> {
    inspect(input).map_err(|e| match e.to_string().as_str() {
        DISABLED | NO_CONFIG => e,
        _ => missing(),
    })
}
