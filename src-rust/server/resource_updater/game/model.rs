//! 游戏交付单描述相对路径和字节摘要；任何脚本和开发目录都不进入客户端。

use super::super::invalid;
pub(super) use super::super::templates::digest;
use crate::server::game_install::{
    manifest::{hex, validate_folder, validate_path},
    prefix_launcher::PrefixLauncher,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

// 约定位置的描述符是启动器与资源仓库之间唯一的包发现入口。
pub(super) const DESCRIPTOR: &str = "manifests/package.json";
pub(super) const CATALOG: &str = "manifests/index.json";
pub(super) const FILE_LIMIT: usize = 32 * 1024 * 1024;

pub(super) fn component(value: &str) -> bool {
    // 允许空格和中文游戏名，排除路径分隔符、隐藏目录和 Git pathspec 语法。
    value.chars().next().is_some_and(char::is_alphanumeric)
        && value.len() <= 180
        && value.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c))
}

pub(super) fn package_folder_name(value: &str) -> bool {
    component(value) && validate_folder(value).is_ok()
}

// 稳定 ID 同时用于数据库和受限 IPC，显示名可以包含中文与空格。
pub(super) fn game_id(value: &str) -> bool {
    let mut bytes = value.bytes();
    let alnum = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit();
    value.len() <= 96 && bytes.next().is_some_and(alnum) && bytes.all(|b| alnum(b) || b"-_".contains(&b))
}

/// 只允许浏览器被动解码的图片类型，脚本或 HTML 不作为游戏媒体。
pub(super) fn picture(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    path.split('/').all(data_component) && [".png", ".jpg", ".jpeg", ".webp"].iter().any(|ext| lower.ends_with(ext))
}

fn data_component(part: &str) -> bool {
    component(part) && !matches!(part, "scripts" | "tests" | "docs" | "node_modules")
}

// 图像类型各有固定文件头，解码器只接收来源配置登记的媒体。
fn bitmap_signature(ext: &str, bytes: &[u8]) -> bool {
    match ext {
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(&[0xff, 0xd8, 0xff]),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
        _ => false,
    }
}

/// 图片除了登记路径还应与声明的格式相符。客户端不向渲染器提供可执行文档。
pub(super) fn validate_data(path: &str, bytes: &[u8]) -> io::Result<()> {
    let lower = path.to_ascii_lowercase();
    let valid = match lower.rsplit('.').next().unwrap_or_default() {
        "json" => serde_json::from_slice::<serde::de::IgnoredAny>(bytes).is_ok(),
        "zst" => sophon_path(path) && bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]),
        "toml" => path == "sources.toml",
        ext => bitmap_signature(ext, bytes),
    };
    valid.then_some(()).ok_or_else(|| invalid(format!("游戏数据格式与文件名不符：{path}")))
}

pub(super) fn data_path(path: &str) -> bool {
    if path == "sources.toml" || picture(path) || sophon_path(path) {
        return true;
    }
    // JSON 只允许位于清单树中。即使交付单手工列入 py、sh、JS，也不会发出请求。
    path.starts_with("manifests/") && path.ends_with(".json") && path.split('/').all(data_component)
}

// 只交付同包规范目录中的 zstd 索引，文件名用官方解压摘要定位版本。
pub(super) fn sophon_path(path: &str) -> bool {
    path.strip_prefix("manifests/sophon/").and_then(|s| s.strip_suffix(".zst")).is_some_and(|s| hex(s, 32))
}

pub(super) fn release_path(path: &str) -> bool {
    path.starts_with("manifests/releases/") && data_path(path) && validate_path(path).is_ok()
}

/// Git 和 HTTPS 共用正向数据类型检查，先分类再读取正文。
pub(in crate::server::resource_updater) fn remote_path(path: &str) -> bool {
    split_remote(path).is_some_and(|(_, relative)| data_path(relative))
}

// Game 的直接子目录构成包边界，不能使用其他包的相对引用。
fn split_remote(path: &str) -> Option<(&str, &str)> {
    let (folder, relative) = path.strip_prefix("Game/")?.split_once('/')?;
    package_folder_name(folder).then_some((folder, relative))
}

/// 忽略其他路径的同名文件和脚本子目录中伪装的包。
pub(in crate::server::resource_updater) fn package_folder(path: &str) -> Option<String> {
    let (folder, relative) = split_remote(path)?;
    (relative == DESCRIPTOR).then(|| folder.to_owned())
}

/// sha256 校验实际文件字节，size 用于下载前建立读取预算。
#[derive(Deserialize, Serialize)]
pub(super) struct DataFile {
    pub path: String,
    pub size: usize,
    pub sha256: String,
}

impl DataFile {
    /// 大小先于摘要比较，镜像返回的错误页面不能进入活动目录。
    pub fn matches(&self, bytes: &[u8]) -> bool {
        self.size == bytes.len() && self.sha256 == digest(bytes)
    }
}

#[derive(Deserialize, Serialize)]
pub(super) struct Package {
    pub id: String,
    pub files: Vec<DataFile>,
    schema: u32,
    #[serde(rename = "type")]
    kind: String,
}

impl Package {
    /// 即使上游文件列表混入开发脚本，也在处理校验信息前将它排除。
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let mut package: Self = serde_json::from_slice(bytes)?;
        if package.schema != 1 || package.kind != "game" || !game_id(&package.id) {
            return Err(invalid("游戏数据包类型、标识或协议错误"));
        }
        package.files.retain(|item| data_path(&item.path) && item.path != DESCRIPTOR);
        validate_files(&package.files)?;
        Ok(package)
    }
}

// 检查同一包中重复路径、大小与总预算，避免不同记录争用同一目的地。
fn validate_files(files: &[DataFile]) -> io::Result<()> {
    let mut paths = HashSet::new();
    let mut total = 0usize;
    for item in files {
        if item.size > FILE_LIMIT || !paths.insert(&item.path) || !valid_sha(&item.sha256) {
            return Err(invalid(format!("无效的游戏数据项 {}", item.path)));
        }
        total = total.saturating_add(item.size);
    }
    // 游戏本体不属于交付清单，为一次配置和清单同步限定独立预算。
    if total > 512 * 1024 * 1024 || files.len() > 8192 || !files.iter().any(|f| f.path == "sources.toml") {
        return Err(invalid("游戏数据包超限或缺少 sources.toml"));
    }
    Ok(())
}

// 交付协议采用发布器输出的小写十六进制摘要。
fn valid_sha(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

#[derive(Deserialize)]
pub(super) struct Config {
    #[serde(default)]
    pub(super) risk_control: crate::server::game_install::rules::Rules,
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(alias = "name")]
    game: String,
    version: super::GameVersion,
    #[serde(default)]
    default_channel: String,
    #[serde(default)]
    default_quality: String,
    #[serde(default)]
    channels: BTreeMap<String, Channel>,
    #[serde(default)]
    quality_names: BTreeMap<String, String>,
    #[serde(default)]
    pub(super) recovery_files: Vec<super::RecoveryFile>,
    entrypoints: Entries,
}

#[derive(Deserialize)]
struct Channel {
    name: Option<String>,
    prefix_launcher: Option<ChannelLauncher>,
}

// 启动配置采用封闭字段，不能把脚本、参数或宿主路径附带给运行时。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChannelLauncher {
    name: String,
    path: String,
    installer: String,
}

// 保留未声明启动器的渠道键，区分明确撤销与无法定位旧渠道。
pub(super) type ChannelLaunchers = BTreeMap<String, Option<(PrefixLauncher, String)>>;

impl ChannelLauncher {
    fn validate(&self) -> io::Result<()> {
        PrefixLauncher::validate_fields(&self.name, &self.path)?;
        let filename = self.installer.strip_prefix("manifests/launchers/").unwrap_or_default();
        if !filename.ends_with(".json") || !component(filename) || validate_path(filename).is_err() {
            return Err(invalid("前缀启动器安装清单必须是 manifests/launchers/ 下的 JSON 文件"));
        }
        Ok(())
    }
}

/// 可选的显示名称由稳定键索引，不参与发布项选择或数据库登记。
#[derive(Debug, Default, Serialize)]
pub(crate) struct ReleaseNames {
    channels: BTreeMap<String, String>,
    qualities: BTreeMap<String, String>,
}

impl Config {
    pub(super) fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        let config: Self = toml::from_slice(bytes).map_err(invalid)?;
        for launcher in config.channels.values().filter_map(|channel| channel.prefix_launcher.as_ref()) {
            launcher.validate()?;
        }
        super::RecoveryFile::validate_all(&config.recovery_files)?;
        Ok(config)
    }

    pub(super) fn release_names(&self) -> ReleaseNames {
        // 兼容只声明渠道键的旧包；渠道表的其他字段由资源维护工具读取。
        let channels =
            self.channels.iter().filter_map(|(key, channel)| channel.name.as_ref().map(|name| (key.clone(), name.clone()))).collect();
        ReleaseNames { channels, qualities: self.quality_names.clone() }
    }

    pub(super) fn has_prefix_launcher(&self) -> bool {
        self.channels.values().any(|channel| channel.prefix_launcher.is_some())
    }

    pub(super) fn take_prefix_launchers(&mut self) -> ChannelLaunchers {
        self.channels
            .iter_mut()
            .map(|(key, channel)| {
                let launcher =
                    channel.prefix_launcher.take().map(|value| (PrefixLauncher { name: value.name, path: value.path }, value.installer));
                (key.clone(), launcher)
            })
            .collect()
    }
}

// 未识别的 TOML 字段不生成动作；只有以下三个入口会映射到本机数据。
#[derive(Deserialize)]
struct Entries {
    catalog: String,
    icon: String,
    // 无背景的游戏仍可登记，空值兼容数据库中非空的文本列。
    #[serde(default)]
    background: String,
}

/// 供游戏库使用的元数据。文件地址始终相对于注册目录。
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
pub(super) struct Game {
    pub id: String,
    pub folder: String,
    pub name: String,
    pub version: super::GameVersion,
    pub catalog: String,
    pub icon: String,
    pub background: String,
    pub channels: Vec<String>,
    pub default_channel: String,
    pub default_quality: String,
    pub revision: String,
}

impl Game {
    /// 交付校验和本机登记使用相同的入口集合，不读取未声明的背景。
    pub fn entries(&self) -> impl Iterator<Item = &str> {
        [&self.icon, &self.background, &self.catalog].into_iter().map(String::as_str).filter(|s| !s.is_empty())
    }

    /// 以配置自身的游戏类型、ID 和注册入口校验数据，拒绝跨包路径。
    pub fn from_bytes(folder: &str, bytes: &[u8]) -> io::Result<Self> {
        Self::from_config(folder, Config::from_bytes(bytes)?)
    }

    pub(super) fn from_config(folder: &str, c: Config) -> io::Result<Self> {
        if !package_folder_name(folder) || c.kind != "game" || !game_id(&c.id) || !c.version.valid() || c.game.trim().is_empty() {
            return Err(invalid(format!("{folder} 游戏配置无效")));
        }
        let e = c.entrypoints;
        if !picture(&e.icon) || (!e.background.is_empty() && !picture(&e.background)) || e.catalog != CATALOG {
            return Err(invalid(format!("{folder} 的媒体或清单入口无效")));
        }
        if !c.default_channel.is_empty() && !c.channels.contains_key(&c.default_channel) {
            return Err(invalid(format!("{folder} 缺少默认渠道")));
        }
        Ok(Self {
            id: c.id,
            folder: folder.to_owned(),
            name: c.game,
            version: c.version,
            catalog: e.catalog,
            icon: e.icon,
            background: e.background,
            channels: c.channels.into_keys().collect(),
            default_channel: c.default_channel,
            default_quality: c.default_quality,
            revision: String::new(),
        })
    }
}
