//! TOML 定义发行版的来源与命名规则，各来源的网络配置在查询时独立校验。
//! 一个仓库可以为多个发行版提供不同命名的附件。

use super::endpoint::{Project, Provider};
use crate::server::{proton::kind::Kind, resource_updater::bundled_manifest, resource_version::ResourceVersion};
use regex::Regex;
use serde::Deserialize;
use std::{collections::HashSet, io, sync::LazyLock};

static SOURCE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}\z").expect("来源标识正则"));

pub(in crate::server::proton) fn valid_source_id(id: &str) -> bool {
    SOURCE_ID.is_match(id)
}

#[derive(Deserialize)]
pub(in crate::server::proton) struct Config {
    version: ResourceVersion,
    // 保留旧表的本机分类和展示能力，网络入口另行要求活动端点。
    api: Option<toml::Table>,
    // 保留作者在 TOML 中定义的顺序，界面按同样的顺序显示。
    pub(super) sources: Vec<Source>,
}

#[derive(Deserialize)]
pub(super) struct Source {
    pub id: String,
    name: Option<String>,
    // 暂存其余字段。某个仓库配置错误时，其他来源仍能查询并更新缓存。
    #[serde(flatten)]
    fields: toml::Table,
}

// 旧版 Forgejo 条目没有 package_type。只取随包资源明确声明为源码的仓库身份。
// 不复用模板中的网络端点、版本列表或下载规则，所有实际请求仍受活动清单控制。
static LEGACY: LazyLock<io::Result<Vec<Repository>>> = LazyLock::new(|| {
    let mut rows = Vec::new();
    for kind in Kind::all()? {
        rows.extend(parse_source_repositories(&bundled_manifest(kind.source())?)?);
    }
    Ok(rows)
});

struct Repository {
    host: String,
    repo: String,
}

impl Repository {
    fn from_source(source: &Source) -> io::Result<Self> {
        let required = |name: &str| {
            source
                .field(name)
                .filter(|text| !text.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| io::Error::other(format!("随包源码仓库缺少 {name}")))
        };
        Ok(Self { host: required("host")?, repo: required("repo")? })
    }

    // 相同仓库路径出现在另一台服务器时属于不同的发行源。
    fn matches(&self, source: &Source) -> bool {
        source.field("host").is_some_and(|host| host.eq_ignore_ascii_case(&self.host)) && source.field("repo") == Some(self.repo.as_str())
    }
}

fn parse_source_repositories(bytes: &[u8]) -> io::Result<Vec<Repository>> {
    let baseline = Config::load(bytes)?;
    let mut repositories = Vec::new();
    // 仅比较同一提供方的条目，不能用显示名称或相同的短 ID 绑定历史安装。
    for source in baseline.sources {
        if source.field("provider") != Some("forgejo_releases") || source.field("package_type") != Some("source") {
            continue;
        }
        repositories.push(Repository::from_source(&source)?);
    }
    // 模板损坏或缺少历史依据时，不把旧源码包当作可安装的二进制包。
    Ok(repositories)
}

impl Config {
    pub fn load(bytes: &[u8]) -> io::Result<Self> {
        let config: Self = toml::from_slice(bytes).map_err(io::Error::other)?;
        config.check_ids()?;
        Ok(config)
    }

    pub fn listed_policy(&self, id: &str) -> io::Result<Option<bool>> {
        self.find(id).map(Source::installable).transpose()
    }

    pub(super) fn source(&self, id: &str) -> io::Result<&Source> {
        self.find(id).ok_or_else(|| io::Error::other("组件来源不存在，请刷新远程列表"))
    }

    fn find(&self, id: &str) -> Option<&Source> {
        // 使用稳定来源 ID，不用用户可随时修改的显示名查找仓库。
        self.sources.iter().find(|source| source.id == id)
    }

    pub(super) fn project(&self, source: &Source) -> io::Result<Project> {
        let name = source.field("provider").ok_or_else(|| io::Error::other("来源缺少提供方"))?;
        let provider = Provider::try_from(name)?;
        let api = self.api.as_ref().ok_or_else(|| io::Error::other(format!("来源 {} 缺少 [api] 表，请配置 api.{name}", source.id)))?;
        let base = api.get(name).and_then(toml::Value::as_str).ok_or_else(|| io::Error::other(format!("来源缺少有效的 api.{name}")))?;
        let url = provider.base_url(base, source.field("host")).map_err(|e| io::Error::other(format!("api.{name} 无效：{e}")))?;
        Project::new(provider, url, source.repo()?)
    }

    // 单独读取安装政策不要求 API，避免离线组件因目录服务配置缺失而无法使用。
    // 旧缓存中即便留有未过期的实际下载链接，也不能绕过新请求的活动配置校验。
    pub fn downloadable(&self, id: &str) -> io::Result<bool> {
        let source = self.source(id)?;
        if !source.installable()? {
            return Ok(false);
        }
        self.project(source)?;
        Ok(true)
    }

    fn check_ids(&self) -> io::Result<()> {
        // 来源 ID 是安装标识的一部分。发布附件的数字 ID 在各仓库间可能重复。
        let mut ids = HashSet::new();
        for source in &self.sources {
            if !valid_source_id(&source.id) || !ids.insert(&source.id) {
                return Err(io::Error::other(format!("无效或重复的 Proton 来源标识 {}", source.id)));
            }
        }
        Ok(())
    }
}

// 组件使用提供方根地址；已有专用模板校验的资源包只复用仓库和附件字段约束。
pub(crate) enum Manifest {
    Component,
    Packages { direct: Option<usize> },
}

impl Manifest {
    pub(crate) fn version(self, bytes: &[u8], publication: bool) -> io::Result<ResourceVersion> {
        let config = Config::load(bytes)?;
        // 本机历史清单只读版本和标识，新请求再按来源逐项报告问题。
        if !publication {
            return Ok(config.version);
        }
        // 远程发布需要覆盖所有架构。直接附件已在入口核对随包授权。
        for (index, source) in config.sources.iter().enumerate() {
            match self {
                Self::Component => {
                    config.project(source)?.listing(source.limit()?)?;
                }
                Self::Packages { direct } if direct == Some(index) => continue,
                Self::Packages { .. } => source.validate_repository()?,
            }
            source.validate_publication()?;
        }
        Ok(config.version)
    }
}

impl Source {
    fn repo(&self) -> io::Result<&str> {
        self.field("repo").ok_or_else(|| io::Error::other("来源缺少仓库名"))
    }

    fn validate_repository(&self) -> io::Result<()> {
        if self.field("provider") != Some("github_releases") {
            return Err(io::Error::other("来源提供方无效"));
        }
        self.limit()?;
        Project::validate_repo(self.repo()?)
    }

    fn validate_publication(&self) -> io::Result<()> {
        self.installable()?;
        // 安装清单可能在另一种架构上消费，逐个验证全部附件数组。
        let assets = self.fields.get("assets");
        let assets = assets.and_then(toml::Value::as_table).ok_or_else(|| io::Error::other("来源缺少有效的 assets 配置"))?;
        for arch in assets.keys() {
            self.patterns(arch)?;
        }
        // 发布时拒绝类型错误的可选项，防止读者采用默认值改变下载行为。
        let prefix = self.fields.get("tag_prefix");
        let checksum = self.fields.get("require_checksum");
        if prefix.is_some_and(|v| !v.is_str()) || checksum.is_some_and(|v| !v.is_bool()) {
            return Err(io::Error::other("来源标签前缀或校验和开关的类型无效"));
        }
        Ok(())
    }

    // V1 的 WineHQ 模板没有 package_type；只按完整仓库身份识别，不猜名字。
    pub fn installable(&self) -> io::Result<bool> {
        if let Some(value) = self.fields.get("package_type") {
            return match value.as_str() {
                Some("binary") => Ok(true),
                Some("source") => Ok(false),
                _ => Err(io::Error::other("来源 package_type 必须为 source 或 binary")),
            };
        }
        self.legacy_installable()
    }

    fn legacy_installable(&self) -> io::Result<bool> {
        // 只有未声明包类型的 Forgejo 来源可能是旧版 WineHQ。
        if self.field("provider") != Some("forgejo_releases") {
            return Ok(true);
        }
        let baseline = LEGACY.as_ref().map_err(|error| io::Error::new(error.kind(), error.to_string()))?;
        Ok(!baseline.iter().any(|repo| repo.matches(self)))
    }

    fn field(&self, key: &str) -> Option<&str> {
        let value = self.fields.get(key)?;
        value.as_str()
    }

    pub fn name(&self) -> &str {
        self.name.as_deref().unwrap_or(&self.id)
    }

    pub fn patterns(&self, arch: &str) -> io::Result<Vec<String>> {
        let assets = self.fields.get("assets");
        let assets = assets.and_then(toml::Value::as_table).ok_or_else(|| io::Error::other("来源缺少有效的 assets 配置"))?;
        // 缺少本机架构时仍展示发行版，且无需访问上游仓库。
        let Some(patterns) = assets.get(arch) else {
            return Ok(Vec::new());
        };
        // 附件模式按原顺序匹配，后项通常兼容旧版通用归档的命名。
        patterns.clone().try_into().map_err(io::Error::other)
    }

    pub fn tag_prefix(&self) -> &str {
        self.field("tag_prefix").unwrap_or("v")
    }

    // 清单可隐藏缺少完整性资料的旧附件，安装仍需验证所选包的摘要。
    pub fn require_checksum(&self) -> bool {
        let value = self.fields.get("require_checksum");
        value.and_then(toml::Value::as_bool).unwrap_or(false)
    }

    pub(super) fn limit(&self) -> io::Result<i64> {
        // 只有列出发布才使用页长；GitHub/Forgejo 详情按发布 ID 获取。
        let limit = self.fields.get("limit");
        match limit {
            None => Ok(100),
            Some(value) => value
                .as_integer()
                .filter(|value| (1..=100).contains(value))
                .ok_or_else(|| io::Error::other("来源分页大小应在 1 至 100 之间")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source_repositories(bytes: &[u8]) -> io::Result<Vec<Repository>> {
        let rows = parse_source_repositories(bytes)?;
        if rows.is_empty() {
            return Err(io::Error::other("缺少源码身份"));
        }
        Ok(rows)
    }

    #[test]
    fn legacy_classification_follows_explicit_resource_declarations() -> io::Result<()> {
        // 两个同名项目只有 host 不同，显示名、顺序和本地 ID 均不参与匹配。
        let template = br#"version="1.0.0"
            [[sources]]
            id="one"
            provider="forgejo_releases"
            host="forge.example"
            repo="team/project"
            package_type="source"
            [[sources]]
            id="two"
            provider="forgejo_releases"
            host="other.example"
            repo="team/project"
            package_type="binary"
        "#;
        let repositories = source_repositories(template)?;
        assert_eq!(repositories.len(), 1);
        let rows = Config::load(template)?;
        assert!(repositories[0].matches(&rows.sources[0]));
        assert!(!repositories[0].matches(&rows.sources[1]));
        Ok(())
    }

    #[test]
    fn missing_baseline_is_not_a_binary_declaration() {
        // 不能以模板本身的旧字段再次触发历史分类，避免递归读取。
        let prefix = "version=1\n[[sources]]\nid='legacy'\nprovider='forgejo_releases'\n";
        for suffix in ["", "package_type='binary'", "package_type='source'\nhost='forge.example'"] {
            let invalid = source_repositories(format!("{prefix}{suffix}").as_bytes());
            assert!(invalid.is_err());
        }
    }
}
