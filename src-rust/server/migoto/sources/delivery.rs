//! 活动声明和排队快照使用同一套仓库、附件和固定版本校验。

use super::{
    PROJECT_BUNNY, PinnedRelease, RESHADE_ADDON, ReleaseUrls, Source, Sources, WWMI_DX12, invalid, origins, pinned_package, valid_id,
    valid_pinned_release, valid_repo,
};
use crate::server::migoto::packages::valid_tag;
use serde::{Deserialize, Serialize};
use std::io;

/// 排队时固定此来源；发行 API 请求仍由工人在账本锁之外执行。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSource {
    pub(in crate::server::migoto) id: String,
    pub(in crate::server::migoto) repo: String,
    pub(in crate::server::migoto) patterns: Vec<String>,
    pub(in crate::server::migoto) pinned: Option<PinnedRelease>,
    pub(in crate::server::migoto) urls: ReleaseUrls,
}

// ZZMIDX12 只锁发行方，另两种还锁清单中的标签与摘要。
pub(super) fn protected_github(id: &str) -> bool {
    matches!(id, PROJECT_BUNNY | WWMI_DX12 | "zzmidx12")
}

// 原版 ZIP 使用去 v 的版本，查询发行和生成下载路径仍保留完整标签。
pub(in crate::server::migoto) fn marker(id: &str) -> &'static str {
    if id == WWMI_DX12 { "{version}" } else { "{tag}" }
}

fn origin_error(id: &str) -> io::Error {
    match id {
        PROJECT_BUNNY => invalid("ProjectBunny 必须使用固定的官方 ZIP 发行包。"),
        WWMI_DX12 => invalid("WWMI-DX12 必须使用固定的官方 ZIP 发行包。"),
        RESHADE_ADDON => origins::reshade_origin(),
        _ => invalid("ZZMIDX12 必须使用独立的官方发行包来源。"),
    }
}

fn check_pin(id: &str, pin: Option<&PinnedRelease>) -> io::Result<()> {
    // 普通来源不能借固定标签绕过发行附件及其伴随清单的发现。
    let Some(pin) = pin else {
        return if pinned_package(id) { Err(origin_error(id)) } else { Ok(()) };
    };
    if !pinned_package(id) {
        return Err(invalid("ProjectBunny 和 WWMI-DX12 之外的来源不能登记固定的官方 ZIP。"));
    }
    if !valid_pinned_release(id, (&pin.version, pin.size, &pin.published_at)) {
        return Err(origin_error(id));
    }
    check_pin_origin(id, pin)
}

fn check_pin_origin(id: &str, pin: &PinnedRelease) -> io::Result<()> {
    match (id, &pin.direct) {
        (RESHADE_ADDON, Some(direct)) => {
            // 运行时摘要与整个安装器绑定，不能混用其他已知版本的 DLL。
            origins::official_reshade((&direct.url, &direct.runtime_sha256), (&pin.version, pin.size, &pin.sha256))
        }
        (RESHADE_ADDON, None) | (_, Some(_)) => Err(origin_error(id)),
        (_, None) => Ok(()),
    }
}

struct Publisher<'a> {
    id: &'a str,
    repo: &'a str,
    assets: &'a [String],
}

impl Publisher<'_> {
    // 授权依据来自另一个发行副本，不是将要下载的活动条目自报的仓库。
    fn approve(&self, (urls, policy): (&ReleaseUrls, &Sources)) -> io::Result<()> {
        if !origins::official_source(policy, (self.id, self.repo), (self.assets, urls)) {
            return Err(origin_error(self.id));
        }
        Ok(())
    }
}

pub(super) fn validate(source: &Source, rules: (&ReleaseUrls, &Sources)) -> io::Result<()> {
    check_pin(&source.id, source.pinned.as_ref())?;
    if source.id == RESHADE_ADDON {
        // 直接附件没有仓库，也不采用可继承的架构附件模式。
        let form = (source.game_id.as_deref(), source.provider.as_deref(), source.repo.as_str(), &source.assets);
        return matches!(form, (None, Some("direct"), "", None)).then_some(()).ok_or_else(|| origin_error(&source.id));
    }
    if source.provider.as_deref() == Some("direct") {
        return Err(origins::reshade_origin());
    }
    if !protected_github(&source.id) {
        return Ok(());
    }
    // 组件来源不能充当游戏映射，也不能切换到不受支持的附件协议。
    if source.game_id.is_some() || source.provider.as_deref() != Some("github_releases") {
        return Err(origin_error(&source.id));
    }
    let assets = source.assets.as_ref().and_then(|a| a.x86_64.as_deref()).unwrap_or_default();
    Publisher { id: &source.id, repo: &source.repo, assets }.approve(rules)
}

fn valid_patterns(id: &str, patterns: &[String]) -> bool {
    let marker = marker(id);
    !patterns.is_empty() && patterns.iter().all(|pattern| asset_pattern(pattern, marker))
}

fn asset_pattern(pattern: &str, marker: &str) -> bool {
    let Some((prefix, suffix)) = pattern.split_once(marker) else { return false };
    // 字面部分禁止路径分隔符、额外占位符及 URL 转义。
    pattern.ends_with(".zip")
        && prefix.len() + suffix.len() <= 127
        && prefix.bytes().chain(suffix.bytes()).all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

impl Source {
    pub(super) fn into_package(self, urls: ReleaseUrls) -> io::Result<PackageSource> {
        let patterns = self.assets.and_then(|a| a.x86_64).unwrap_or_default();
        // 兼容仅含映射的旧清单，但不为缺失的附件规则推测资源地址。
        if self.id != RESHADE_ADDON && (self.provider.as_deref() != Some("github_releases") || !valid_patterns(&self.id, &patterns)) {
            return Err(invalid(format!("3DMigoto 来源 {} 不支持 GitHub ZIP 发行附件。", self.id)));
        }
        Ok(PackageSource { id: self.id, repo: self.repo, patterns, pinned: self.pinned, urls })
    }
}

impl PackageSource {
    pub(in crate::server::migoto) fn check(&self, id: &str, version: &str) -> io::Result<()> {
        // 来自磁盘的选择必须仍属于该任务；损坏的标签不能进入网络请求。
        if self.id != id || !valid_id(id) || !valid_tag(version) {
            return Err(invalid("已排队的 3DMigoto 下载标识无效。"));
        }
        self.check_route(id)?;
        check_pin(id, self.pinned.as_ref())?;
        // 同一父任务的标签不能复用另一版本的固定摘要。
        if self.pinned.as_ref().is_some_and(|pin| pin.version != version) {
            return Err(invalid(format!("{id} 不支持所请求的发行标签 {version}。")));
        }
        if protected_github(id) {
            let publisher = Publisher { id, repo: &self.repo, assets: &self.patterns };
            return origins::with_policy(|policy| publisher.approve((&self.urls, policy)));
        }
        Ok(())
    }

    fn check_route(&self, id: &str) -> io::Result<()> {
        if id == RESHADE_ADDON {
            if !self.repo.is_empty() || !self.patterns.is_empty() {
                return Err(origin_error(id));
            }
            return Ok(());
        }
        // 恢复的 GitHub 快照不能使用直接附件入口或缺省命名模式。
        if !valid_repo(&self.repo) || !valid_patterns(id, &self.patterns) {
            return Err(invalid("已排队的 3DMigoto 下载来源无效。"));
        }
        self.urls.validate()
    }
}
