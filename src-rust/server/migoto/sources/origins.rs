//! 新任务与历史任务共用已验签的发行方、模板和附件身份。

use super::{
    Archive, Sources, asset_name,
    catalog::{self, with_policy},
    invalid,
};
use crate::server::migoto::endpoint::endpoint;
use serde::{Deserialize, Serialize};
use std::io;
use url::Url;

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::migoto) struct ReleaseUrls {
    releases_url: String,
    release_url: String,
    pub download_url: String,
}

// 最早的队列快照不含地址模板，始终使用兼容区的原始协议。
pub(in crate::server::migoto) fn legacy() -> io::Result<&'static ReleaseUrls> {
    catalog::bundled()?.github_releases.as_ref().ok_or_else(|| invalid("随包分发的历史配置缺少发行地址。"))
}

impl ReleaseUrls {
    pub fn validate(&self) -> io::Result<()> {
        // 登记时检查三种请求所需的路径段，不联网，也不使用真实发行标签。
        let field = |key| move |e| invalid(format!("github_releases.{key} 无效：{e}"));
        self.releases("owner/repo", 1).map_err(field("releases_url"))?;
        self.release("owner/repo", "tag").map_err(field("release_url"))?;
        attachment(&self.download_url, ("owner/repo", "tag"), "file.zip").map_err(field("download_url"))?;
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

// 固定包必须正好有一个匹配规则，不许在多个候选中偷偷替换附件。
fn pattern<'a>(config: &'a Sources, id: &str, repo: &str) -> Option<&'a str> {
    let mut candidates = config.sources.iter().filter(|source| source.id == id);
    let entry = candidates.next()?;
    if entry.repo != repo || candidates.next().is_some() {
        return None;
    }
    let [pattern] = entry.assets.as_ref()?.x86_64.as_deref()? else { return None };
    Some(pattern)
}

pub(super) fn official_source(config: &Sources, (id, repo): (&str, &str), (patterns, urls): (&[String], Option<&ReleaseUrls>)) -> bool {
    // 旧映射缺少模板时只核对发行方和附件，不授予发起下载的权限。
    config.routes().any(|route| {
        matches!(patterns, [asset] if urls.is_none_or(|urls| route.github_releases.as_ref() == Some(urls)) && pattern(route, id, repo) == Some(asset.as_str()))
    })
}

pub(in crate::server::migoto) fn reject_alias(repo: &str) -> io::Result<()> {
    with_policy(|policy| reject_repo(policy, repo))
}

pub(super) fn reject_repo(policy: &Sources, repo: &str) -> io::Result<()> {
    // GitHub 仓库名不区分大小写。换 ID 不能把现行或历史受保护来源降成普通 ZIP。
    let protected = |s: &super::Source| Archive::for_id(&s.id).protected() && s.repo.eq_ignore_ascii_case(repo);
    if policy.routes().flat_map(|route| &route.sources).any(protected) {
        return Err(invalid("3DMigoto 发行计划不能用其他 ID 代替受保护的发行方。"));
    }
    Ok(())
}

pub(in crate::server::migoto) fn official_asset((id, repo): (&str, &str), url: &str, member: (&str, &str)) -> io::Result<()> {
    let check = |config: &Sources| {
        let origin = config.github_releases.as_ref().map(|urls| urls.download_url.as_str());
        origin == Some(url) && pattern(config, id, repo).and_then(|p| asset_name(p, member.1)).as_deref() == Some(member.0)
    };
    // 已冻结的旧计划保留原发行方；不能把一个新地址套在仍待恢复的旧附件上。
    with_policy(|policy| policy.routes().any(check).then_some(()).ok_or_else(|| invalid("发行计划不符合固定的官方 ZIP。")))
}

pub(in crate::server::migoto) fn reshade_origin() -> io::Error {
    invalid("ReShade 必须使用固定的官方完整附加组件安装器。")
}

// 旧回执不含 DLL 摘要。先按版本和安装器原始字节唯一匹配，再取相同授权的 DLL。
fn reshade_installer<'a>(policy: &'a Sources, (version, size, hash): (&str, u64, &[u8; 32])) -> io::Result<&'a super::DirectDownload> {
    let pin = policy.reshade_pin(version)?;
    pin.direct.as_ref().filter(|_| pin.installer() == (size, hash)).ok_or_else(reshade_origin)
}

// 返回副本，不让旧缓存的借用跨越活动清单更新。
pub(in crate::server::migoto) fn reshade_runtime(identity: (&str, u64, &[u8; 32])) -> io::Result<[u8; 32]> {
    with_policy(|policy| Ok(reshade_installer(policy, identity)?.runtime_sha256))
}

pub(in crate::server::migoto) fn official_reshade(route: (&str, &[u8; 32]), identity: (&str, u64, &[u8; 32])) -> io::Result<()> {
    with_policy(|policy| match_reshade(policy, route, identity))
}

pub(super) fn match_reshade(policy: &Sources, route: (&str, &[u8; 32]), identity: (&str, u64, &[u8; 32])) -> io::Result<()> {
    let direct = reshade_installer(policy, identity)?;
    ((direct.url.as_str(), &direct.runtime_sha256) == route).then_some(()).ok_or_else(reshade_origin)
}

// 直接安装器的附件名取自已批准的 URL，不能套用 GitHub ZIP 模板。
pub(in crate::server::migoto) fn direct_name(url: &str) -> io::Result<&str> {
    url.rsplit_once('/').map(|(_, name)| name).ok_or_else(reshade_origin)
}

#[cfg(test)]
mod tests;
