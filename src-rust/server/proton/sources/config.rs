//! TOML 定义发行版的来源与命名规则，各来源的网络配置在查询时独立校验。
//! 一个仓库可以为多个发行版提供不同命名的附件。

use super::remote::https_url;
use crate::server::resource_version::ResourceVersion;
use regex::Regex;
use serde::Deserialize;
use std::{collections::HashSet, io, sync::LazyLock};
use url::Url;

static SOURCE_ID: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9][a-zA-Z0-9_-]{0,47}\z").expect("来源标识正则"));
static REPOSITORY: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[A-Za-z0-9_-]+/[A-Za-z0-9_-][A-Za-z0-9_.-]*\z").expect("仓库名正则"));
static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\A[a-zA-Z0-9.-]+\z").expect("Forgejo 主机名正则"));

pub(in crate::server::proton) fn valid_source_id(id: &str) -> bool {
    SOURCE_ID.is_match(id)
}

#[derive(Deserialize)]
pub(in crate::server::proton) struct Config {
    version: ResourceVersion,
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

#[derive(Deserialize)]
#[serde(tag = "provider")]
enum Provider {
    #[serde(rename = "github_releases")]
    Github { repo: String },
    #[serde(rename = "forgejo_releases")]
    Forgejo { host: String, repo: String },
    #[serde(rename = "gitlab_releases")]
    Gitlab { repo: String },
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

    pub(super) fn source(&self, id: &str) -> io::Result<&Source> {
        // 使用稳定来源 ID，不用用户可随时修改的显示名查找仓库。
        self.sources.iter().find(|source| source.id == id).ok_or_else(|| io::Error::other("组件来源不存在，请刷新远程列表"))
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
pub(crate) fn manifest_version(bytes: &[u8], publication: bool) -> io::Result<ResourceVersion> {
    let config = Config::load(bytes)?;
    if publication {
        for source in &config.sources {
            source.validate_publication()?;
        }
    }
    Ok(config.version)
}

impl Source {
    fn validate_publication(&self) -> io::Result<()> {
        self.listing_url()?;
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
        let field = |key| self.fields.get(key).and_then(toml::Value::as_str);
        let winehq = field("provider") == Some("forgejo_releases")
            && field("host").is_some_and(|host| host.eq_ignore_ascii_case("codeberg.org"))
            && field("repo") == Some("vkd3d/vkd3d");
        Ok(!winehq)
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
        let prefix = self.fields.get("tag_prefix");
        prefix.and_then(toml::Value::as_str).unwrap_or("v")
    }

    // 清单可隐藏缺少完整性资料的旧附件，安装仍需验证所选包的摘要。
    pub fn require_checksum(&self) -> bool {
        let value = self.fields.get("require_checksum");
        value.and_then(toml::Value::as_bool).unwrap_or(false)
    }

    pub fn endpoint(&self) -> io::Result<(Url, &'static str)> {
        let provider: Provider = self.fields.clone().try_into().map_err(io::Error::other)?;
        let (base, repo, limit_key) = match provider {
            Provider::Github { repo } => ("https://api.github.com/repos".to_owned(), repo, "per_page"),
            Provider::Forgejo { host, repo } => (forgejo_base(&host)?, repo, "limit"),
            Provider::Gitlab { repo } => return gitlab_endpoint(&repo),
        };
        // 仓库名必须是 owner/repo，避免被解释为其它 API 路径。
        if !REPOSITORY.is_match(&repo) {
            return Err(io::Error::other("仓库名无效"));
        }
        Ok((https_url(&format!("{base}/{repo}/releases"))?, limit_key))
    }

    pub fn listing_url(&self) -> io::Result<Url> {
        // GitHub 和 Forgejo 的分页大小参数不同，使用规范地址合并同仓库的查询。
        let (mut url, key) = self.endpoint()?;
        // 详情只需要仓库地址，分页大小仅在列出发布时检查。
        let limit = match self.fields.get("limit") {
            None => 100,
            Some(value) => value
                .as_integer()
                .filter(|value| (1..=100).contains(value))
                .ok_or_else(|| io::Error::other("来源分页大小应在 1 至 100 之间"))?,
        };
        url.query_pairs_mut().append_pair(key, &limit.to_string());
        Ok(url)
    }
}

fn forgejo_base(host: &str) -> io::Result<String> {
    // 主机名独立校验，避免配置中的路径片段影响 API 根路径。
    if !HOST.is_match(host) {
        return Err(io::Error::other("Forgejo 主机名无效"));
    }
    Ok(format!("https://{host}/api/v1/repos"))
}

// GitLab 项目路径作为一个编码过的 API 路径分量传递。
fn gitlab_endpoint(repo: &str) -> io::Result<(Url, &'static str)> {
    if !REPOSITORY.is_match(repo) {
        return Err(io::Error::other("仓库名无效"));
    }
    let mut endpoint = https_url("https://gitlab.com/api/v4/projects")?;
    endpoint.path_segments_mut().map_err(|()| io::Error::other("GitLab API 地址无效"))?.extend([repo, "releases"]);
    Ok((endpoint, "per_page"))
}
