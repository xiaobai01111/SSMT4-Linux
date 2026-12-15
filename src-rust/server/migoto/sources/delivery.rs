//! 活动声明和排队快照使用同一套仓库、附件和固定版本校验。

use super::{
    Archive, PinnedRelease, ReleaseUrls, Source, Sources, archives::valid_patterns, artifacts, catalog, compiler, invalid, origins,
    overtone, pinned_package, valid_id, valid_pinned_release, valid_repo,
};
use crate::server::migoto::packages::valid_tag;
use serde::{Deserialize, Serialize};
use std::io;

/// 排队时固定此来源；发行 API 请求仍由工人在账本锁之外执行。
#[derive(Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(crate) struct PackageSource {
    pub(in crate::server::migoto) id: String,
    pub(in crate::server::migoto) repo: String,
    pub(in crate::server::migoto) patterns: Vec<String>,
    pub(in crate::server::migoto) pinned: Option<PinnedRelease>,
    // 只读旧映射或直接附件无需 GitHub 模板。缺省时不能据此发起在线仓库请求。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in crate::server::migoto) urls: Option<ReleaseUrls>,
}

fn origin_error(id: &str) -> io::Error {
    match id {
        _ if Archive::for_id(id) == Archive::Proxy => invalid("ProjectBunny 必须使用固定的官方 ZIP 发行包。"),
        _ if Archive::for_id(id) == Archive::Addon => invalid("附加组件必须使用固定的官方 ZIP 发行包。"),
        _ if artifacts::is_installer(id) => origins::reshade_origin(),
        _ => invalid("ZZMIDX12 必须使用独立的官方发行包来源。"),
    }
}

fn check_pin(id: &str, pin: Option<&PinnedRelease>, policy: &Sources) -> io::Result<()> {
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
    check_pin_origin(id, pin, policy)
}

fn check_pin_origin(id: &str, pin: &PinnedRelease, policy: &Sources) -> io::Result<()> {
    match (id == artifacts::installer()?, &pin.direct) {
        (true, Some(direct)) => {
            // 运行时摘要与整个安装器绑定，不能混用其他已知版本的 DLL。
            origins::match_reshade(policy, (&direct.url, &direct.runtime_sha256), (&pin.version, pin.size, &pin.sha256))
        }
        (true, None) | (false, Some(_)) => Err(origin_error(id)),
        (false, None) => Ok(()),
    }
}

struct Publisher<'a> {
    id: &'a str,
    repo: &'a str,
    assets: &'a [String],
}

impl Publisher<'_> {
    // 只有通过签名验证的来源可以核准仓库与附件模板。
    fn approve(&self, (urls, policy): (Option<&ReleaseUrls>, &Sources)) -> io::Result<()> {
        if !origins::official_source(policy, (self.id, self.repo), (self.assets, urls)) {
            return Err(origin_error(self.id));
        }
        Ok(())
    }
}

pub(super) fn validate(source: &Source, rules: (Option<&ReleaseUrls>, &Sources)) -> io::Result<()> {
    check_pin(&source.id, source.pinned.as_ref(), rules.1)?;
    if source.id == artifacts::installer()? {
        // 直接附件没有仓库，也不采用可继承的架构附件模式。
        let form = (source.game_id.as_deref(), source.provider.as_deref(), source.repo.as_str(), &source.assets);
        return matches!(form, (None, Some("direct"), "", None)).then_some(()).ok_or_else(|| origin_error(&source.id));
    }
    if source.provider.as_deref() == Some("direct") {
        return Err(origins::reshade_origin());
    }
    if !Archive::for_id(&source.id).protected() {
        return origins::reject_repo(rules.1, &source.repo);
    }
    // 组件来源不能充当游戏映射，也不能切换到不受支持的附件协议。
    if source.game_id.is_some() || source.provider.as_deref() != Some("github_releases") {
        return Err(origin_error(&source.id));
    }
    let assets = source.assets.as_ref().and_then(|a| a.x86_64.as_deref()).unwrap_or_default();
    Publisher { id: &source.id, repo: &source.repo, assets }.approve(rules)
}

impl Source {
    // 只读映射可以省略附件。一旦声明 x86_64 模板，清单验收和实际下载就必须遵守相同规则。
    pub(super) fn validate_assets(&self) -> io::Result<()> {
        if let Some(patterns) = self.assets.as_ref().and_then(|assets| assets.x86_64.as_deref())
            && (self.provider.as_deref() != Some("github_releases") || !valid_patterns(&self.id, patterns))
        {
            return Err(invalid(format!("3DMigoto 来源 {} 的 x86_64 发行附件模板或协议无效。", self.id)));
        }
        Ok(())
    }

    pub(super) fn into_package(self, urls: Option<ReleaseUrls>) -> io::Result<PackageSource> {
        let patterns = self.assets.and_then(|a| a.x86_64).unwrap_or_default();
        // 兼容仅含映射的旧清单，但不为缺失的附件规则推测资源地址。
        if self.id != artifacts::installer()?
            && (self.provider.as_deref() != Some("github_releases") || !valid_patterns(&self.id, &patterns))
        {
            return Err(invalid(format!("3DMigoto 来源 {} 不支持 GitHub ZIP 发行附件。", self.id)));
        }
        Ok(PackageSource { id: self.id, repo: self.repo, patterns, pinned: self.pinned, urls })
    }
}

impl PackageSource {
    pub(in crate::server::migoto) fn github(&self) -> io::Result<&ReleaseUrls> {
        self.urls.as_ref().ok_or_else(|| invalid("3DMigoto 活动清单缺少 [github_releases]，无法查询或下载仓库发行附件。"))
    }

    // 直接安装器有自己的地址和摘要授权，不借用仓库发行模板。
    pub(in crate::server::migoto) fn require_download(&self) -> io::Result<()> {
        let direct = [artifacts::installer()?, artifacts::native()?, artifacts::compiler()?];
        if !direct.contains(&self.id.as_str()) {
            self.github()?;
        }
        Ok(())
    }

    pub(in crate::server::migoto) fn check(&self, id: &str, version: &str) -> io::Result<()> {
        // 来自磁盘的选择必须仍属于该任务；损坏的标签不能进入网络请求。
        if self.id != id || !valid_id(id) || !valid_tag(version) {
            return Err(invalid("已排队的 3DMigoto 下载标识无效。"));
        }
        if id == artifacts::compiler()? {
            let expected = compiler::source(version)?;
            return (self == &expected).then_some(()).ok_or_else(compiler::unknown);
        }
        if id == artifacts::native()? {
            // 排队快照只能选择整组官方附件，不能附加自定义模板或直接安装器。
            let expected = overtone::release(version)?.source()?;
            return (self == &expected).then_some(()).ok_or_else(overtone::unknown);
        }
        catalog::with_policy(|policy| self.check_release(id, version, policy))
    }

    // 仅仓库附件与 ReShade 可使用旧版 provider、模板和可选固定标签。
    fn check_release(&self, id: &str, version: &str, policy: &Sources) -> io::Result<()> {
        self.check_route(id)?;
        // 一次恢复只读取一个签名快照，检查途中资源更新不会混用两组来源。
        check_pin(id, self.pinned.as_ref(), policy)?;
        // 同一父任务的标签不能复用另一版本的固定摘要。
        if self.pinned.as_ref().is_some_and(|pin| pin.version != version) {
            return Err(invalid(format!("{id} 不支持所请求的发行标签 {version}。")));
        }
        if Archive::for_id(id).protected() {
            let publisher = Publisher { id, repo: &self.repo, assets: &self.patterns };
            return publisher.approve((Some(self.github()?), policy));
        }
        if id != artifacts::installer()? {
            origins::reject_repo(policy, &self.repo)?;
        }
        Ok(())
    }

    fn check_route(&self, id: &str) -> io::Result<()> {
        if id == artifacts::installer()? {
            if !self.repo.is_empty() || !self.patterns.is_empty() {
                return Err(origin_error(id));
            }
            return Ok(());
        }
        // 恢复的 GitHub 快照不能使用直接附件入口或缺省命名模式。
        if !valid_repo(&self.repo) || !valid_patterns(id, &self.patterns) {
            return Err(invalid("已排队的 3DMigoto 下载来源无效。"));
        }
        self.github()?.validate()
    }
}
