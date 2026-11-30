//! 从活动 TOML 获取 Proton 发布清单，安装时按发布和附件标识复查下载信息。
//! 目录查询与链接解析共享来源配置及安装标识，归档包由下载服务处理。

mod config;
mod gitlab;
mod network;
pub(super) use network::temporary;
mod pages;
mod release;
mod remote;
pub(crate) use config::manifest_version;
pub(super) use config::{Config, valid_source_id};

#[cfg(test)]
mod tests;

use self::{
    config::Source,
    pages::Listings,
    release::Published,
    remote::{Fetch, RELEASE_LIMIT},
};
use super::model::{Family, Release, Version};
use std::{collections::HashSet, io};
use url::Url;

pub(super) fn list(data: &[u8], arch: &str, fresh: &HashSet<String>) -> io::Result<Vec<Family>> {
    // 传入的字节与缓存指纹使用同一份快照，查询期间不会重新读取 TOML。
    let config = Config::load(data)?;
    Sources::new(config, arch, &remote::client()).list(fresh)
}

pub(super) fn resolve(data: &[u8], arch: &str, id: &str) -> io::Result<Release> {
    let config = Config::load(data)?;
    Sources::new(config, arch, &remote::client()).resolve(id)
}

// 旧收据即使已移除来源配置，也可从完全匹配本协议的附件标识还原来源 ID。
pub(super) fn release_family(id: &str) -> Option<&str> {
    Selection::from_id(id).ok().map(|selection| selection.source)
}

pub(super) fn require_binary(installable: bool) -> io::Result<()> {
    if installable { Ok(()) } else { Err(io::Error::other("仅提供源码，不能安装")) }
}

// 同一份查询配置可以使用 HTTPS 客户端或固定的测试响应。
struct Sources<'a> {
    config: Config,
    arch: &'a str,
    fetch: &'a Fetch<'a>,
}

impl<'a> Sources<'a> {
    fn new(config: Config, arch: &'a str, fetch: &'a Fetch<'a>) -> Self {
        Self { config, arch, fetch }
    }

    fn list(&self, fresh: &HashSet<String>) -> io::Result<Vec<Family>> {
        // 查询计划先记录配置错误，只有有效且适用于本机的来源参与网络请求。
        let plans: Vec<_> = self.config.sources.iter().map(|source| Query::for_source(source, self.arch, fresh)).collect();
        // 共用仓库和分页大小的变体只请求一次发布列表。
        let urls = plans
            .iter()
            .filter_map(|plan| {
                let query = plan.as_ref().ok()?.as_ref()?;
                Some(&query.url)
            })
            .collect();
        let listings = pages::fetch_all(urls, self.fetch)?;
        // 页面仍按 TOML 排序，无本机附件和来源失败使用不同的回执。
        let families = self.config.sources.iter().zip(&plans).map(|(source, plan)| {
            let versions = match plan {
                Ok(Some(query)) => query.versions(&listings, self.arch),
                Ok(None) => Ok(Vec::new()),
                Err(error) => Err(error.to_string()),
            };
            family(source, versions)
        });
        Ok(families.collect())
    }

    fn resolve(&self, id: &str) -> io::Result<Release> {
        let selection = Selection::from_id(id)?;
        // 版本可以被用户从来源表移除，安装需使用当前活动配置。
        let source = self.config.source(selection.source)?;
        require_binary(source.installable()?)?;
        let release = selection.load(source, self.fetch)?;
        let changed = || io::Error::other("上游附件已变化，请刷新远程列表");
        let package = release.package(&source.patterns(self.arch)?, source.tag_prefix()).ok_or_else(changed)?;
        // 以完整标识复核来源、发布和附件，再请求所选包的校验文件。
        let info = package.version(source, self.arch);
        if info.id != id {
            return Err(changed());
        }
        // GitLab 的链接列表不附摘要，安装时查询所选文件的仓库元数据。
        let (endpoint, _) = source.endpoint()?;
        if gitlab::matches(&endpoint) {
            return gitlab::resolve(endpoint, package.name(), info);
        }
        package.resolve(info, self.fetch)
    }
}

struct Query<'a> {
    source: &'a Source,
    url: Url,
    // 交给本来源独立筛选，其他来源可以用不同模式处理同一份发布列表。
    patterns: Vec<String>,
}

impl<'a> Query<'a> {
    fn for_source(source: &'a Source, arch: &str, fresh: &HashSet<String>) -> io::Result<Option<Self>> {
        // 目录层会把这行换回完整快照；保留配置位置使失败重查不会改变页面顺序。
        if fresh.contains(&source.id) {
            return Ok(None);
        }
        source.installable()?;
        let patterns = source.patterns(arch)?;
        if patterns.is_empty() {
            return Ok(None);
        }
        // 无本架构附件时无需校验上游地址，也不浪费一次网络请求。
        let url = source.listing_url()?;
        Ok(Some(Self { source, url, patterns }))
    }

    fn versions(&self, listings: &Listings<'_>, arch: &str) -> Result<Vec<Version>, String> {
        let listed = listings.get(&self.url).ok_or("缺少 Proton 来源查询结果")?;
        // 同仓库的不同来源按各自的命名规则从共享结果选出包。
        let versions = listed
            .as_ref()
            .map_err(ToString::to_string)?
            .iter()
            .filter_map(|release| release.package(&self.patterns, self.source.tag_prefix()))
            .filter_map(|package| package.listed(self.source, arch).transpose());
        // 某个附件的地址无效时，整组交给缓存回退，避免发布半份新清单。
        versions.collect::<io::Result<_>>().map_err(|error| error.to_string())
    }
}

fn family(source: &Source, versions: Result<Vec<Version>, String>) -> Family {
    let (versions, error) = match versions {
        Ok(versions) => (versions, None),
        Err(error) => (Vec::new(), Some(error)),
    };
    // 缓存层按来源设置获取时间，失败来源可继续展示原来的时间和版本。
    Family {
        id: source.id.clone(),
        name: source.name().to_owned(),
        installable: source.installable().unwrap_or(false),
        versions,
        error,
        fetched_at: None,
    }
}

struct Selection<'a> {
    source: &'a str,
    // 保留 ID 的原始文本，确保最终响应与用户选择的完整标识相同。
    release: &'a str,
}

impl<'a> Selection<'a> {
    fn from_id(text: &'a str) -> io::Result<Self> {
        let invalid = || io::Error::other("Proton 发布标识无效");
        let (source, ids) = text.split_once('.').ok_or_else(invalid)?;
        let (release, asset) = ids.split_once('.').ok_or_else(invalid)?;
        // 发布 ID 会进入 API 路径，发布和附件都只接受十进制标识。
        if !config::valid_source_id(source) || !decimal(release) || !decimal(asset) {
            return Err(invalid());
        }
        Ok(Self { source, release })
    }

    fn load(&self, source: &Source, fetch: &Fetch<'_>) -> io::Result<Published> {
        let (mut url, _) = source.endpoint()?;
        if gitlab::matches(&url) {
            return find_gitlab_release(&source.listing_url()?, self.release, fetch);
        }
        // 发布较早且已离开首页时，仍可直接按 ID 查询并复核原附件。
        url.path_segments_mut().map_err(|()| io::Error::other("上游地址无效"))?.push(self.release);
        let response = fetch(&url, RELEASE_LIMIT)?;
        serde_json::from_slice(&response.body).map_err(io::Error::other)
    }
}

fn decimal(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

// GitLab 详情按标签寻址，而界面标识使用固定数字。重新分页以复核所选发布。
fn find_gitlab_release(url: &Url, id: &str, fetch: &Fetch<'_>) -> io::Result<Published> {
    let id: u64 = id.parse().map_err(io::Error::other)?;
    let releases = pages::read_pages(url, fetch)?;
    releases.into_iter().find(|release| release.id == id).ok_or_else(|| io::Error::other("上游发布已变化，请刷新远程列表"))
}
