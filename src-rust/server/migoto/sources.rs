//! 活动资源清单将稳定的导入器 ID 绑定到游戏；资源库条目不能启动游戏。

mod adapters;
mod delivery;
mod importer;
mod origins;

use super::invalid;
use crate::server::{
    filesystem::{descriptor, open_existing},
    game_install::{
        manifest::{hex, valid_id},
        transfer::decode,
    },
};
use adapters::{Dx12Adapter, Vulkan};
pub(crate) use delivery::PackageSource;
pub(super) use delivery::marker;
pub(crate) use importer::Importer;
pub(super) use origins::{ReleaseUrls, attachment, direct_name, legacy, official_asset, official_reshade, reshade_origin, reshade_runtime};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

const SOURCE_LIMIT: u64 = 1024 * 1024;

pub(super) const PROJECT_BUNNY: &str = "projectbunny";
pub(super) const WWMI_DX12: &str = "wwmi-dx12";
pub(super) const RESHADE_ADDON: &str = "reshade-addon";

pub(super) fn pinned_package(id: &str) -> bool {
    matches!(id, PROJECT_BUNNY | WWMI_DX12 | RESHADE_ADDON)
}

// 只有原版 WWMI 的附件名去掉标签前缀；GitHub URL 中的标签保持原样。
pub(super) fn zip_tag<'a>(source: &str, tag: &'a str) -> &'a str {
    if source == WWMI_DX12 { tag.strip_prefix('v').unwrap_or(tag) } else { tag }
}

// 清单和历史收据共用字段边界；冻结任务不会回读当前清单。
pub(super) fn valid_pinned_release(source: &str, (version, size, published_at): (&str, u64, &str)) -> bool {
    let stable = if source == RESHADE_ADDON { stable_version(version) } else { stable_tag(version, 'v') };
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

// 独立 ProjectBunny DLL 与可选的托管 INI 使用不同的校验和部署路径。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Dx12 {
    #[serde(default)]
    importer: Dx12Importer,
    argument: String,
    pub(super) version: String,
    sha256: String,
    // 这是设置页投影，不允许配置文件自行声明下载包。
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    pub(super) package: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter: Option<Dx12Adapter>,
}

// 旧版 [sources.dx12] 专指 ProjectBunny；其他实现不能借用它的单 DLL 校验与部署方式。
#[derive(Debug, Default, Deserialize, Serialize)]
enum Dx12Importer {
    #[default]
    #[serde(rename = "projectbunny")]
    ProjectBunny,
}

// 仅供显示；不包含启动参数或 DLL 摘要。
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Dx12Status {
    importer: Dx12StatusImporter,
    version: String,
}

#[derive(Debug, Deserialize, Serialize)]
enum Dx12StatusImporter {
    #[serde(rename = "wwmi-dx12-rt")]
    WwmiDx12Rt,
}

fn stable_tag(tag: &str, prefix: char) -> bool {
    tag.strip_prefix(prefix).is_some_and(stable_version)
}

fn stable_version(version: &str) -> bool {
    let parsed = semver::Version::parse(version);
    parsed.is_ok_and(|version| version.pre.is_empty() && version.build.is_empty())
}

impl Dx12 {
    fn valid(&self) -> bool {
        let flag = self.argument.strip_prefix('-').unwrap_or_default();
        // 渲染参数必须是一个开关，不能夹带路径、引号或第二个参数。
        flag.len() <= 63
            && flag.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && flag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            && stable_tag(&self.version, 'v')
            && hex(&self.sha256, 64)
    }
}

#[derive(Deserialize)]
struct Sources {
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
    provider: Option<String>,
    assets: Option<Assets>,
    dx12: Option<Dx12>,
    dx12_status: Option<Dx12Status>,
    wwmi_dx12: Option<WwmiDx12Mapping>,
    vulkan: Option<Vulkan>,
    pinned: Option<PinnedRelease>,
}

#[derive(Deserialize)]
// 运行时只下载 x86_64；发布清单的其他架构仍由通用仓库校验检查。
struct Assets {
    x86_64: Option<Vec<String>>,
}

#[derive(Deserialize, Serialize)]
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

#[derive(Deserialize, Serialize)]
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
fn validate_source(source: &Source, rules: (&ReleaseUrls, &Sources)) -> io::Result<()> {
    if !valid_id(&source.id) || source.name.trim().is_empty() || (source.id != RESHADE_ADDON && !valid_repo(&source.repo)) {
        return Err(invalid(format!("来源 {:?} 的 ID、名称或仓库无效。", source.id)));
    }
    validate_dx12_source(source)?;
    validate_wwmi_mapping(source)?;
    delivery::validate(source, rules)?;
    adapters::validate_source(source)
}

fn validate_dx12_source(source: &Source) -> io::Result<()> {
    // WWMI 仍可登记 DX11；状态字段不授权任何 DX12 启动参数。
    if source.dx12.as_ref().is_some_and(|dx12| source.id == "wwmi" || source.game_id.is_none() || !dx12.valid()) {
        return Err(invalid(format!("来源 {} 的 ProjectBunny DX12 固定版本、摘要或启动参数无效。", source.id)));
    }
    if source
        .dx12_status
        .as_ref()
        .is_some_and(|status| source.id != "wwmi" || source.game_id.is_none() || !stable_tag(&status.version, 'v'))
    {
        return Err(invalid(format!("来源 {} 的 WWMI-DX12-RT 状态无效。", source.id)));
    }
    Ok(())
}

fn validate_wwmi_mapping(source: &Source) -> io::Result<()> {
    // 原版必须关联到鸣潮本身；RT 的登记不能赋予它启动权限。
    if let Some(mapping) = &source.wwmi_dx12
        && ((source.id.as_str(), source.game_id.as_deref(), mapping.package.as_str()) != ("wwmi", Some("wuthering-waves"), WWMI_DX12)
            || mapping.reshade.as_deref().is_some_and(|id| id != RESHADE_ADDON))
    {
        return Err(invalid(format!("来源 {} 的 WWMI-DX12 原版游戏或发行包映射无效。", source.id)));
    }
    Ok(())
}

fn validate_mappings(sources: &[Source], rules: (&ReleaseUrls, &Sources)) -> io::Result<()> {
    let mut ids = HashSet::new();
    let mut games = HashSet::new();
    for source in sources {
        validate_source(source, rules)?;
        // 通用资源库也占用导入器 ID，不能与同名游戏导入器并存。
        if !ids.insert(source.id.as_str()) {
            return Err(invalid(format!("导入器 ID 重复：{}。", source.id)));
        }
        if let Some(game_id) = source.game_id.as_deref() {
            register_game(&mut games, (&source.id, game_id))?;
        }
    }
    validate_mapping_dependencies(sources, &ids)
}

fn validate_mapping_dependencies(sources: &[Source], ids: &HashSet<&str>) -> io::Result<()> {
    // 独立发行包必须先登记，游戏映射才能使用对应运行库。
    if !ids.contains(WWMI_DX12) && sources.iter().any(|source| source.wwmi_dx12.is_some()) {
        return Err(invalid("已登记 WWMI-DX12 原版但缺少独立的发行包来源。"));
    }
    if !ids.contains(RESHADE_ADDON) && sources.iter().any(Source::uses_reshade) {
        return Err(invalid("已登记托管 ReShade 但缺少完整附加组件发行包。"));
    }
    adapters::validate_registration(sources, ids)
}

impl Source {
    fn uses_reshade(&self) -> bool {
        self.wwmi_dx12.as_ref().and_then(|mapping| mapping.reshade.as_ref()).is_some()
    }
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
    let sources: Sources = toml::from_slice(bytes).map_err(io::Error::other)?;
    // 只有完全没有模板的旧清单沿用历史地址；显式配置损坏必须直接报告。
    let urls = match &sources.github_releases {
        Some(urls) => {
            urls.validate()?;
            urls
        }
        None => legacy()?,
    };
    let validate = |policy: &Sources| validate_mappings(&sources.sources, (urls, policy));
    // 普通来源不依赖固定发行方的离线授权表。
    if sources.sources.iter().any(|source| delivery::protected_github(&source.id)) {
        origins::with_policy(validate)?;
    } else {
        validate(&sources)?;
    }
    Ok(sources)
}

// 仅当专用校验通过，才标出由固定配置授权、无需走仓库协议校验的条目。
pub(crate) fn validate_sources(bytes: &[u8]) -> io::Result<Option<usize>> {
    let sources = parse_sources(bytes)?;
    Ok(sources.sources.iter().position(|source| source.id == RESHADE_ADDON))
}

pub(super) fn parse_importers(bytes: &[u8]) -> io::Result<Vec<Importer>> {
    Ok(importer::project(parse_sources(bytes)?.sources))
}

fn read_sources(directory: &Path) -> io::Result<Vec<u8>> {
    // 每次从活动目录打开当前清单；同步资源后无需重新启动桌面。
    let dir = open_existing(directory)?;
    // 从已打开的目录定位清单，拒绝文件链接，也不阻塞等待管道的另一端。
    let mut options = File::options();
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let options = options.read(true);
    let file = options.open(descriptor(&dir).join("sources.toml"))?;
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
fn importer_directory(data_dir: &Path) -> std::path::PathBuf {
    crate::development_resources().map_or_else(|| data_dir.join("resource/3DMigoto"), |root| root.join("3DMigoto"))
}

pub(super) fn importers(data_dir: &Path) -> io::Result<Vec<Importer>> {
    let directory = importer_directory(data_dir);
    // 尚未同步等价于没有已登记来源；损坏和无权限不能被当作空清单。
    match read_sources(&directory).and_then(|bytes| parse_importers(&bytes)) {
        Err(error) if error.kind() == io::ErrorKind::NotFound && crate::development_resources().is_none() => Ok(Vec::new()),
        result => result.map_err(|error| invalid(format!("无法读取 3DMigoto 来源 {}：{error}", directory.join("sources.toml").display()))),
    }
}

pub(super) fn package(data_dir: &Path, id: &str) -> io::Result<PackageSource> {
    if !valid_id(id) {
        return Err(invalid("3DMigoto 来源 ID 无效。"));
    }
    let directory = importer_directory(data_dir);
    let bytes =
        read_sources(&directory).map_err(|e| io::Error::new(e.kind(), format!("{}：{e}", directory.join("sources.toml").display())))?;
    let config = parse_sources(&bytes)?;
    config
        .sources
        .into_iter()
        .find(|source| source.id == id)
        .ok_or_else(|| invalid(format!("未登记的 3DMigoto 来源：{id}。")))?
        .into_package(config.github_releases.map_or_else(|| legacy().cloned(), Ok)?)
}
