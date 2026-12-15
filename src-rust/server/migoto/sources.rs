//! 活动资源清单将稳定的导入器 ID 绑定到游戏；资源库条目不能启动游戏。

mod adapters;
mod archives;
#[cfg(test)]
mod bindings;
pub(super) mod catalog;
pub(super) mod compiler;
mod delivery;
mod importer;
mod origins;
pub(super) mod overtone;
mod selection;

use super::{artifacts, invalid};
use crate::server::migoto::Protocol;
use crate::server::{
    filesystem::{descriptor, open_existing},
    game_install::{
        manifest::{valid_id, validate_path},
        transfer::decode,
    },
    resource_updater::manifest::signed_package_path,
    resource_version::ResourceVersion,
};
use adapters::{Dx12Adapter, Vulkan};
pub(super) use archives::{Archive, asset_name, frozen_tag};
pub(crate) use delivery::PackageSource;
pub(crate) use importer::Importer;
pub(super) use origins::{
    ReleaseUrls, attachment, direct_name, legacy, official_asset, official_reshade, reject_alias, reshade_origin, reshade_runtime,
};
use overtone::Overtone;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const SOURCE_LIMIT: u64 = 1024 * 1024;

#[cfg(test)]
pub(super) const RESHADE_ADDON: &str = "reshade-addon";

pub(super) fn pinned_package(id: &str) -> bool {
    artifacts::is_native(id) || artifacts::is_compiler(id) || Archive::for_id(id).pinned()
}

// 清单和历史收据共用字段边界；冻结任务不会回读当前清单。
pub(super) fn valid_pinned_release(source: &str, (version, size, published_at): (&str, u64, &str)) -> bool {
    // 版本格式由可信包身份选择，声明失效时不能改用普通仓库的标签协议。
    let (Ok(installer), Ok(native)) = (artifacts::installer(), artifacts::native()) else { return false };
    let stable = if source == installer || source == native { stable_version(version) } else { stable_tag(version, 'v') };
    // 收据的发布时间必须可解析，展示时才能按真实发行记录排序。
    stable && (1..=super::packages::ZIP_LIMIT).contains(&size) && OffsetDateTime::parse(published_at, &Rfc3339).is_ok()
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WwmiDx12Mapping {
    package: String,
    #[serde(deserialize_with = "pinned_sha256")]
    runtime_sha256: [u8; 32],
    reshade: Option<String>,
}

// 配置属于本次游戏启动，不改变插件、核心和 ReShade 的部署身份。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields, rename_all(serialize = "camelCase"))]
pub(crate) struct WwmiSession {
    argument: String,
    // 只有早于 1.0.3 的旧映射未记录游戏相对根。新表即使在老版本内也必须完整。
    client_root: Option<String>,
}

impl WwmiSession {
    fn legacy() -> Option<Self> {
        Some(Self { argument: super::registry::layout().ok()?.legacy_argument.clone(), client_root: None })
    }

    fn valid(&self) -> bool {
        valid_renderer_argument(&self.argument)
            && self.client_root.as_ref().is_some_and(|root| root.len() <= 1024 && validate_path(root).is_ok())
    }
}

// 只描述直启时交给游戏的参数，发行方启动器不使用它。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dx11 {
    argument: String,
}

// Serde 默认也按位置解码结构体，先要求 TOML 表，避免把 ["-flag"] 当作具名声明。
fn table<'de, D: serde::Deserializer<'de>, T: serde::de::DeserializeOwned>(deserializer: D) -> Result<Option<T>, D::Error> {
    let table = toml::Table::deserialize(deserializer)?;
    table.try_into().map(Some).map_err(serde::de::Error::custom)
}

// 独立 ProjectBunny DLL 与可选的托管 INI 使用不同的校验和部署路径。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dx12 {
    #[serde(default)]
    importer: Option<String>,
    argument: String,
    pub(super) version: String,
    sha256: String,
    // 这是设置页投影，不允许配置文件自行声明下载包。
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub(super) package: Option<String>,
    #[serde(default, deserialize_with = "table", skip_serializing_if = "Option::is_none")]
    pub adapter: Option<Dx12Adapter>,
}

impl Dx12 {
    // 已有清单的可选代理标识可省略，错误或未知的显式值必须拒绝。
    pub(super) fn proxy(&self) -> io::Result<&str> {
        match self.importer.as_deref() {
            Some(id) => Ok(id),
            None => super::registry::legacy_proxy(),
        }
    }
}

// 仅供显示；不包含启动参数或 DLL 摘要。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dx12Status {
    importer: String,
    version: String,
}

pub(super) fn stable_tag(tag: &str, prefix: char) -> bool {
    tag.strip_prefix(prefix).is_some_and(stable_version)
}

pub(super) fn stable_version(version: &str) -> bool {
    let parsed = semver::Version::parse(version);
    parsed.is_ok_and(|version| version.pre.is_empty() && version.build.is_empty())
}

// 渲染参数必须是一个开关，不能夹带路径、引号或第二个参数。
pub(crate) fn valid_renderer_argument(argument: &str) -> bool {
    let flag = argument.strip_prefix('-').unwrap_or_default();
    flag.len() <= 63
        && flag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

#[derive(Deserialize)]
struct Sources {
    #[serde(default)]
    overtone_releases: Vec<overtone::Release>,
    #[serde(default)]
    overtone_compilers: Vec<PinnedRelease>,
    #[serde(default)]
    reshade_releases: Vec<PinnedRelease>,
    #[serde(default)]
    release_routes: Vec<Sources>,
    release_selection: Option<catalog::Selection>,
    version: Option<ResourceVersion>,
    github_releases: Option<ReleaseUrls>,
    sources: Vec<Source>,
}

// 仓库字段可省略只为注册直接附件；仓库来源仍由 validate_source 逐条核对。
#[derive(Deserialize)]
struct Source {
    id: String,
    name: String,
    #[serde(default)]
    repo: String,
    game_id: Option<String>,
    loaders: Option<Vec<super::MigotoMode>>,
    optimize_dx11_ini: Option<bool>,
    provider: Option<String>,
    assets: Option<Assets>,
    #[serde(default, deserialize_with = "table")]
    dx11: Option<Dx11>,
    dx12_package: Option<String>,
    #[serde(default, deserialize_with = "table")]
    dx12: Option<Dx12>,
    #[serde(default, deserialize_with = "table")]
    dx12_status: Option<Dx12Status>,
    #[serde(default, deserialize_with = "table")]
    overtone: Option<Overtone>,
    #[serde(default, deserialize_with = "table")]
    overtone_compiler: Option<compiler::Compiler>,
    #[serde(default, deserialize_with = "table")]
    wwmi_dx12: Option<WwmiDx12Mapping>,
    #[serde(default, deserialize_with = "table")]
    wwmi_session: Option<WwmiSession>,
    #[serde(default, deserialize_with = "table")]
    vulkan: Option<Vulkan>,
    pinned: Option<PinnedRelease>,
}

#[derive(Deserialize)]
// 运行时只下载 x86_64；发布清单的其他架构仍由通用仓库校验检查。
struct Assets {
    x86_64: Option<Vec<String>>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct PinnedRelease {
    pub version: String,
    pub size: u64,
    #[serde(deserialize_with = "pinned_sha256", serialize_with = "serialize_digest")]
    pub sha256: [u8; 32],
    pub published_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) direct: Option<DirectDownload>,
}

impl PinnedRelease {
    // 同标签的复用只比较附件大小和摘要，不以发布时间证明正文身份。
    pub(super) fn installer(&self) -> (u64, &[u8; 32]) {
        (self.size, &self.sha256)
    }
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct DirectDownload {
    pub url: String,
    #[serde(deserialize_with = "pinned_sha256", serialize_with = "serialize_digest")]
    pub runtime_sha256: [u8; 32],
}

// 将 ZIP 摘要解码为固定宽度的凭据，不能与单独的启动 DLL 摘要混用。
fn pinned_sha256<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
    let digest = String::deserialize(deserializer)?;
    if !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(serde::de::Error::custom("固定 SHA-256 必须使用十六进制字符。"));
    }
    let decoded = decode(&digest);
    decoded.map_err(serde::de::Error::custom)
}

fn serialize_digest<S: serde::Serializer>(digest: &[u8; 32], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&crate::checksum::hex(digest))
}

pub(super) fn valid_repo(repo: &str) -> bool {
    // 活动来源提供的是 GitHub owner/name，不是 URL 或任意相对路径。
    repo.split_once('/').is_some_and(|(owner, name)| valid_repo_part(owner) && valid_repo_part(name))
}

// 不允许代表当前目录或父目录的段，防止仓库地址归一化到其他位置。
fn valid_repo_part(part: &str) -> bool {
    !part.is_empty() && !matches!(part, "." | "..") && part.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
}

// 在筛掉通用条目之前检查全部行，损坏的分发清单不能部分生效。
fn validate_source(source: &Source, rules: (Option<&ReleaseUrls>, &Sources)) -> io::Result<()> {
    if !valid_id(&source.id) || source.name.trim().is_empty() || (source.id != artifacts::installer()? && !valid_repo(&source.repo)) {
        return Err(invalid(format!("来源 {:?} 的 ID、名称或仓库无效。", source.id)));
    }
    // 发行方入口可以独立声明优化策略。公共库和未绑定游戏的来源连显式关闭也不能声明。
    if source.optimize_dx11_ini.is_some() && (source.game_id.is_none() || Archive::for_id(&source.id) == Archive::Library) {
        return Err(invalid(format!("来源 {} 不是游戏导入器，不能声明 optimize_dx11_ini。", source.id)));
    }
    // 旧清单可省略直启参数。显式声明时，公共运行库即使误填 game_id 也不能成为导入器。
    if let Some(dx11) = &source.dx11
        && (source.game_id.is_none() || Archive::for_id(&source.id) == Archive::Library || !valid_renderer_argument(&dx11.argument))
    {
        return Err(invalid(format!("来源 {} 的游戏绑定或 DX11 启动参数无效，请检查 [sources.dx11] 的 argument。", source.id)));
    }
    if source.game_id.is_some() && Archive::for_id(&source.id) == Archive::Library {
        return Err(invalid("XXMI 公共库不能登记游戏。"));
    }
    adapters::validate_dx12_source(source)?;
    adapters::validate_wwmi_mapping(source)?;
    overtone::validate(source, rules.1)?;
    delivery::validate(source, rules)?;
    adapters::validate_source(source)
}

impl Source {
    // 显式列表限定当前游戏能使用的协议，重复项必须报错，空列表明确禁用。
    fn validate_loaders(&self) -> io::Result<()> {
        let Some(modes) = &self.loaders else { return Ok(()) };
        let mut seen = HashSet::new();
        if self.game_id.is_none() || modes.iter().any(|mode| !seen.insert(mode.folder())) {
            return Err(invalid("加载器必须绑定游戏，且登记不能重复。"));
        }
        Ok(())
    }
}

fn validate_mappings(sources: &[Source], rules: (Option<&ReleaseUrls>, &Sources)) -> io::Result<()> {
    let mut ids = HashSet::new();
    let mut games = HashSet::new();
    for source in sources {
        validate_source(source, rules)?;
        source.validate_loaders()?;
        // 通用资源库也占用导入器 ID，不能与同名游戏导入器并存。
        if !ids.insert(source.id.as_str()) {
            return Err(invalid(format!("导入器 ID 重复：{}。", source.id)));
        }
        if let Some(game_id) = source.game_id.as_deref() {
            register_game(&mut games, (&source.id, game_id))?;
        }
    }
    adapters::validate_registration(sources, &ids)
}

// 每个有效游戏只能关联一个导入器，不按清单顺序处理冲突。
fn register_game<'a>(games: &mut HashSet<&'a str>, (source, game): (&str, &'a str)) -> io::Result<()> {
    if !valid_id(game) {
        return Err(invalid(format!("导入器 {source} 的 game_id 无效。")));
    }
    if !games.insert(game) {
        return Err(invalid(format!("游戏 {game} 重复登记了导入器。")));
    }
    Ok(())
}

fn parse_sources(bytes: &[u8]) -> io::Result<Sources> {
    super::registry::validate()?;
    let mut sources: Sources = toml::from_slice(bytes).map_err(io::Error::other)?;
    // 检查远程候选时只能用同一份签名正文，不能提前改变已安装的发行选择。
    let signed = catalog::verify_if_required(bytes, &sources)?;
    let policy = match signed.as_deref() {
        Some(policy) => {
            sources.select(policy)?;
            policy
        }
        None => catalog::bundled()?,
    };
    // 未配置模板时仍能校验游戏映射和离线收据，不能据此生成新请求。
    let urls = sources.github_releases.as_ref();
    if let Some(urls) = urls {
        urls.validate()?;
    }
    // 同一份发行方授权既核准受保护 ID，也阻止将受保护仓库改挂到普通 ID。
    validate_mappings(&sources.sources, (urls, policy))?;
    sources.validate_contract()?;
    Ok(sources)
}

// 仅当专用校验通过，才标出由固定配置授权、无需走仓库协议校验的条目。
pub(crate) fn validate_sources(bytes: &[u8]) -> io::Result<Option<usize>> {
    let sources = parse_sources(bytes)?;
    let installer = artifacts::installer()?;
    Ok(sources.sources.iter().position(|source| source.id == installer))
}

impl Importer {
    // 普通直启仅复用资源声明的参数，无需安装 Mod 或读取桥接器配置。
    pub(super) fn renderer_argument(&self, mode: super::MigotoMode) -> Option<&str> {
        if !self.capabilities().iter().any(|capability| capability.mode == mode) {
            return None;
        }
        Some(match mode.protocol() {
            Protocol::Importer => &self.dx11.as_ref()?.argument,
            Protocol::Proxy | Protocol::Adapter => &self.dx12.as_ref()?.argument,
            Protocol::Addon => &self.wwmi_session.as_ref()?.argument,
            Protocol::Native => &self.overtone.as_ref()?.argument,
        })
    }
}

pub(super) fn parse_importers(bytes: &[u8]) -> io::Result<Vec<Importer>> {
    importer::project(parse_sources(bytes)?.sources)
}

fn read_sources(path: &Path) -> io::Result<Vec<u8>> {
    let directory = path.parent().ok_or_else(|| invalid("签名包清单缺少父目录"))?;
    let name = path.file_name().ok_or_else(|| invalid("签名包清单缺少文件名"))?;
    // 每次从活动目录打开当前清单；同步资源后无需重新启动桌面。
    let dir = open_existing(directory)?;
    // 从已打开的目录定位清单，拒绝文件链接，也不阻塞等待管道的另一端。
    let mut options = File::options();
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let options = options.read(true);
    let file = options.open(descriptor(&dir).join(name))?;
    // 打开后再查类型，确保校验与读取使用同一个文件。
    if !file.metadata()?.is_file() {
        return Err(invalid("配置必须是普通文件。"));
    }
    // 即使文件在读取中增长，读入的字节数也不能超过预算探针。
    let mut bytes = Vec::new();
    file.take(SOURCE_LIMIT + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > SOURCE_LIMIT {
        return Err(invalid("配置超过 1 MiB。"));
    }
    Ok(bytes)
}

// 开发模式只认当前工作树，静态桌面读取所选数据目录中的活动清单。
fn source_path(data_dir: &Path) -> io::Result<PathBuf> {
    let relative = signed_package_path()?;
    Ok(crate::development_resources().map_or_else(|| data_dir.join("resource").join(relative), |root| root.join(relative)))
}

pub(super) fn importers(data_dir: &Path) -> io::Result<Vec<Importer>> {
    super::registry::validate()?;
    let path = source_path(data_dir)?;
    // 尚未同步等价于没有已登记来源；损坏和无权限不能被当作空清单。
    let parsed = match read_sources(&path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && crate::development_resources().is_none() => return Ok(Vec::new()),
        result => result.and_then(|bytes| parse_importers(&bytes)),
    };
    // 只有尚未同步的活动清单可视作无条目，解析过程中缺失的可信声明必须报告。
    let entries = parsed.map_err(|error| invalid(format!("无法读取签名包来源 {}：{error}", path.display())))?;
    importer::bind_games(data_dir, entries)
}

pub(super) fn package(data_dir: &Path, id: &str) -> io::Result<PackageSource> {
    if !valid_id(id) {
        return Err(invalid("3DMigoto 来源 ID 无效。"));
    }
    let path = source_path(data_dir)?;
    let bytes = read_sources(&path).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", path.display())))?;
    let config = parse_sources(&bytes)?;
    if id == artifacts::compiler()? {
        return compiler::package(&config.sources);
    }
    if id == artifacts::native()? {
        return overtone::package(&config.sources);
    }
    config
        .sources
        .into_iter()
        .find(|source| source.id == id)
        .ok_or_else(|| invalid(format!("未登记的 3DMigoto 来源：{id}。")))?
        .into_package(config.github_releases)
}
