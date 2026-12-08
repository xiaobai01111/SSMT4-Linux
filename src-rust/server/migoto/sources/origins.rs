//! 下载地址来自活动清单；固定发行方由安装包自带的独立副本核准，不接受活动条目给自己授权。

use super::{RESHADE_ADDON, Sources, invalid, marker, read_sources};
use crate::server::migoto::endpoint::endpoint;
use serde::{Deserialize, Serialize};
use std::{io, path::Path, sync::LazyLock};
use url::Url;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct ReleaseUrls {
    releases_url: String,
    release_url: String,
    pub download_url: String,
}

// 固定历史协议和 ReShade 官方附件的独立信任规则。
static V1: LazyLock<io::Result<Sources>> = LazyLock::new(|| crate::distribution::bundled_sources("3dmigoto-releases-v1.toml"));

fn v1() -> io::Result<&'static Sources> {
    V1.as_ref().map_err(|e| io::Error::new(e.kind(), e.to_string()))
}

pub(in crate::server::migoto) fn legacy() -> io::Result<&'static ReleaseUrls> {
    v1()?.github_releases.as_ref().ok_or_else(|| invalid("随包分发的历史配置缺少发行地址。"))
}

impl ReleaseUrls {
    pub fn validate(&self) -> io::Result<()> {
        // 登记时检查三种请求所需的路径段，不联网，也不使用真实发行标签。
        self.releases("owner/repo", 1)?;
        self.release("owner/repo", "tag")?;
        attachment(&self.download_url, ("owner/repo", "tag"), "file.zip")?;
        Ok(())
    }

    pub fn releases(&self, repo: &str, page: usize) -> io::Result<Url> {
        // 只从协议追加分页参数，响应中的 Link 不能更改下一页的站点。
        let mut url = endpoint(&self.releases_url, &[("{repo}", repo)])?;
        url.query_pairs_mut().append_pair("per_page", "100").append_pair("page", &page.to_string());
        Ok(url)
    }

    pub fn release(&self, repo: &str, tag: &str) -> io::Result<Url> {
        endpoint(&self.release_url, &[("{repo}", repo), ("{tag}", tag)])
    }
}

pub(in crate::server::migoto) fn attachment(template: &str, (repo, tag): (&str, &str), name: &str) -> io::Result<Url> {
    endpoint(template, &[("{repo}", repo), ("{tag}", tag), ("{name}", name)])
}

// 安装位置相对宿主定位，不从调用者当前目录或玩家的数据卷取得信任规则。
fn bundle(root: &Path) -> io::Result<Sources> {
    let bytes = read_sources(&root.join("3DMigoto"))?;
    toml::from_slice(&bytes).map_err(io::Error::other)
}

// 安装包可离线使用。只允许旧布局缺失这份规则，不能把损坏或无权读取当作缺失。
static INSTALLED: LazyLock<io::Result<Option<Sources>>> = LazyLock::new(|| {
    let Some((root, _)) = crate::distribution::application()? else { return Ok(None) };
    match bundle(&root.join("resource")) {
        Ok(config) => Ok(Some(config)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
});

fn policy(config: Option<&Sources>) -> io::Result<&Sources> {
    match config {
        Some(config) if config.github_releases.is_some() => Ok(config),
        _ => v1(),
    }
}

pub(super) fn with_policy<T>(check: impl FnOnce(&Sources) -> io::Result<T>) -> io::Result<T> {
    // 开发宿主以工作树为发行方，未提交的清单更改也要在下一次操作生效。
    if let Some(root) = crate::development_resources() {
        let config = bundle(root)?;
        return check(policy(Some(&config))?);
    }
    let installed = INSTALLED.as_ref().map_err(|e| io::Error::new(e.kind(), e.to_string()))?;
    check(policy(installed.as_ref())?)
}

// 固定包必须正好有一个匹配规则，不许在多个候选中偷偷替换附件。
fn pattern<'a>(config: &'a Sources, id: &str, repo: &str) -> Option<&'a str> {
    let entry = config.sources.iter().find(|source| source.id == id && source.repo == repo)?;
    let [pattern] = entry.assets.as_ref()?.x86_64.as_deref()? else { return None };
    Some(pattern)
}

pub(super) fn official_source(config: &Sources, (id, repo): (&str, &str), (patterns, urls): (&[String], &ReleaseUrls)) -> bool {
    matches!(patterns, [asset] if config.github_releases.as_ref() == Some(urls) && pattern(config, id, repo) == Some(asset.as_str()))
}

fn matches_name(pattern: &str, id: &str, (name, tag): (&str, &str)) -> bool {
    let Some((prefix, suffix)) = pattern.split_once(marker(id)) else { return false };
    name.strip_prefix(prefix).and_then(|s| s.strip_suffix(suffix)) == Some(tag)
}

pub(in crate::server::migoto) fn official_asset((id, repo): (&str, &str), url: &str, member: (&str, &str)) -> io::Result<()> {
    let check = |config: &Sources| {
        let origin = config.github_releases.as_ref().map(|urls| urls.download_url.as_str());
        origin == Some(url) && pattern(config, id, repo).is_some_and(|p| matches_name(p, id, member))
    };
    // 已冻结的旧计划保留原发行方；不能把一个新地址套在仍待恢复的旧附件上。
    if check(v1()?) {
        return Ok(());
    }
    with_policy(|policy| check(policy).then_some(()).ok_or_else(|| invalid("发行计划不符合固定的官方 ZIP。")))
}

pub(in crate::server::migoto) fn reshade_origin() -> io::Error {
    invalid("ReShade 必须使用固定的官方完整附加组件安装器。")
}

fn reshade_installer(identity: (&str, u64, &[u8; 32])) -> io::Result<&'static super::DirectDownload> {
    // 即使在开发环境也不能以活动清单或本地收据为运行库摘要的信任依据。
    v1()?
        .sources
        .iter()
        .filter(|source| source.id == RESHADE_ADDON)
        .filter_map(|source| source.pinned.as_ref())
        .find(|pin| (pin.version.as_str(), pin.size, &pin.sha256) == identity)
        .and_then(|pin| pin.direct.as_ref())
        .ok_or_else(reshade_origin)
}

pub(in crate::server::migoto) fn reshade_runtime(identity: (&str, u64, &[u8; 32])) -> io::Result<&'static [u8; 32]> {
    Ok(&reshade_installer(identity)?.runtime_sha256)
}

pub(in crate::server::migoto) fn official_reshade((url, runtime): (&str, &[u8; 32]), identity: (&str, u64, &[u8; 32])) -> io::Result<()> {
    let direct = reshade_installer(identity)?;
    // 匹配固定副本后仍确认地址可由实际传输使用。
    if (direct.url.as_str(), &direct.runtime_sha256) != (url, runtime) || endpoint(url, &[]).is_err() {
        return Err(reshade_origin());
    }
    Ok(())
}

// 直接安装器的附件名取自已批准的 URL，不能套用 GitHub ZIP 模板。
pub(in crate::server::migoto) fn direct_name(url: &str) -> io::Result<&str> {
    url.rsplit_once('/').map(|(_, name)| name).ok_or_else(reshade_origin)
}
