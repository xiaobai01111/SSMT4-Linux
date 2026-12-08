//! TOML 定义发行版的来源与命名规则，各来源的网络配置在查询时独立校验。
//! 一个仓库可以为多个发行版提供不同命名的附件。

use super::endpoint::{Project, Provider};
use crate::{distribution::bundled_sources, server::resource_version::ResourceVersion};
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
    // 清单配置 API 根地址；只有未迁移的清单才从历史表补入。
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

static LEGACY: LazyLock<io::Result<Legacy>> = LazyLock::new(|| bundled_sources("component-sources-v1.toml"));

fn legacy() -> io::Result<&'static Legacy> {
    LEGACY.as_ref().map_err(|error| io::Error::new(error.kind(), error.to_string()))
}

#[derive(Deserialize)]
struct Legacy {
    api: toml::Table,
    source_only: LegacySource,
}

#[derive(Deserialize)]
struct LegacySource {
    provider: String,
    host: String,
    repo: String,
}

impl LegacySource {
    fn matches(&self, source: &Source) -> bool {
        source.field("provider") == Some(self.provider.as_str())
            && source.field("host").is_some_and(|host| host.eq_ignore_ascii_case(&self.host))
            && source.field("repo") == Some(self.repo.as_str())
    }
}

impl Config {
    pub fn load(bytes: &[u8]) -> io::Result<Self> {
        let config: Self = toml::from_slice(bytes).map_err(io::Error::other)?;
        config.check_ids()?;
        Ok(config)
    }

    pub fn installable(&self, id: &str) -> io::Result<bool> {
        self.source(id)?.installable()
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
        let api = match &self.api {
            Some(api) => api,
            None => &legacy()?.api,
        };
        let base = api.get(name).and_then(toml::Value::as_str).ok_or_else(|| io::Error::other("来源缺少有效的 API 根地址"))?;
        let repo = source.field("repo").ok_or_else(|| io::Error::other("来源缺少仓库名"))?;
        let url = provider.base_url(base, source.field("host"))?;
        Project::new(provider, url, repo)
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

/// 发布候选须校验所有架构与提供方；已有用户配置仍允许单个来源独立报告查询错误。
pub(crate) fn manifest_version(bytes: &[u8], publication: bool, validated_direct: Option<usize>) -> io::Result<ResourceVersion> {
    let config = Config::load(bytes)?;
    if publication {
        // 专用校验已认证的直接附件不走仓库协议；全部来源仍共用清单结构和 ID 校验。
        for (_, source) in config.sources.iter().enumerate().filter(|(index, _)| Some(*index) != validated_direct) {
            source.validate_publication(&config)?;
        }
    }
    Ok(config.version)
}

impl Source {
    fn validate_publication(&self, config: &Config) -> io::Result<()> {
        config.project(self)?.listing(self.limit()?)?;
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
        // 只有未声明包类型的 Forgejo 来源可能是旧版 WineHQ。
        if self.field("provider") != Some("forgejo_releases") {
            return Ok(true);
        }
        Ok(!legacy()?.source_only.matches(self))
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
