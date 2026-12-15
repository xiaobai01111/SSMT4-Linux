//! 从已登记的发行接口获取元数据；只采用清单匹配的附件名，不跟随响应给出的下载链接。

#[cfg(test)]
use super::LIBRARY;
use super::{MANIFEST, MANIFEST_LIMIT, PackagePlan, PackageRow, Version, ZIP_LIMIT, invalid, plan::Attachment, valid_tag};
use crate::server::{
    game_install::{manifest::hex, transfer::decode},
    http,
    migoto::sources::{PackageSource, asset_name},
};
use serde::Deserialize;
use std::io;
use ureq::{
    Agent, Body,
    http::{HeaderMap, Response},
};

// 按页限定 JSON 响应；单页响应中还含 GitHub 发布说明等无关字段。
// 分页时逐页应用预算，较早的可用版本不受累计响应大小限制。
const PAGE_LIMIT: u64 = 16 * 1024 * 1024;

// 未公开的草稿或无发布日期的记录没有可列出的版本。
#[derive(Deserialize)]
struct Release {
    tag_name: String,
    draft: bool,
    published_at: Option<String>,
    assets: Vec<Asset>,
}

// GitHub 的旧附件可能没有 digest；新附件的任何摘要都必须有可验证算法。
#[derive(Deserialize)]
struct Asset {
    name: String,
    size: u64,
    state: String,
    digest: Option<String>,
}

struct Package {
    row: PackageRow,
    zip: Asset,
    manifest: Option<Asset>,
    asset_pattern: Option<String>,
}

impl Asset {
    fn supported(&self, limit: u64) -> bool {
        (1..=limit).contains(&self.size)
            && self.digest.as_deref().is_none_or(|digest| digest.strip_prefix("sha256:").is_some_and(|hash| hex(hash, 64)))
    }

    // 冻结计划直接保存摘要字节，恢复时不再解释上游字符串。
    fn into_attachment(self) -> io::Result<Attachment> {
        let sha256 = self
            .digest
            .as_deref()
            .map(|digest| digest.strip_prefix("sha256:").ok_or_else(|| invalid("GitHub 附件摘要算法无效。")).and_then(decode))
            .transpose()?;
        Ok(Attachment { name: self.name, size: self.size, sha256 })
    }
}

impl Release {
    fn package(self, source: &PackageSource) -> Option<Package> {
        // 不按 `prerelease` 过滤，已发布且附件匹配的预发行也可选择。
        if self.draft || !valid_tag(&self.tag_name) {
            return None;
        }
        let published_at = self.published_at?;
        let mut assets = self.assets;
        let (zip, asset_pattern) = take_zip(&mut assets, &source.patterns, &self.tag_name)?;
        let needs_manifest = super::sources::Archive::for_id(&source.id) == super::sources::Archive::Library;
        let manifest = if needs_manifest { assets.into_iter().find(|a| a.name == MANIFEST && a.state == "uploaded") } else { None };
        // 旧核心库只有 ZIP，缺少独立的 DLL 签名清单；仍显示版本但不可安装。
        // 可下载只表示元数据满足条件；附件内容和核心库签名仍须在安装时验证。
        let downloadable = zip.supported(ZIP_LIMIT) && (!needs_manifest || manifest.as_ref().is_some_and(|a| a.supported(MANIFEST_LIMIT)));
        Some(Package {
            row: PackageRow {
                version: Version { version: self.tag_name, size: zip.size, published_at },
                downloadable: Some(downloadable),
                sha256: None,
            },
            zip,
            manifest,
            asset_pattern,
        })
    }
}

fn take_zip(assets: &mut Vec<Asset>, patterns: &[String], tag: &str) -> Option<(Asset, Option<String>)> {
    // 不用 release 自动生成的源码 ZIP，也不把其他手动安装附件当作发行包。
    // 清单的附件模式顺序决定同一发行中多个候选的优先级。
    patterns.iter().find_map(|pattern| {
        let expected = asset_name(pattern, tag)?;
        // GitHub 尚未完成上传的附件不能抢占可用候选。
        let index = assets.iter().position(|asset| asset.state == "uploaded" && asset.name == expected)?;
        let frozen = pattern.contains("{version}").then(|| pattern.clone());
        Some((assets.swap_remove(index), frozen))
    })
}

fn next_page(headers: &HeaderMap) -> bool {
    // 只用 Link 判定还有下页；目标仍由来源仓库生成，而非访问响应提供的地址。
    headers
        .get_all("link")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|value| value.split(';').skip(1).any(|attr| attr.trim() == "rel=\"next\""))
}

// 拒绝 HTTP 206 等部分响应，元数据必须从完整响应开始读取。
fn request_full_body(client: &Agent, url: &str) -> io::Result<Response<Body>> {
    let response = client.get(url).call().map_err(ureq::Error::into_io)?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(invalid(format!("GitHub 未返回完整正文 (HTTP {status})。")));
    }
    Ok(response)
}

/// 列全活动来源的匹配版本，也保留附件不完整的历史版本供展示。
pub(super) fn releases(source: &PackageSource) -> io::Result<Vec<PackageRow>> {
    // 元数据客户端复用 GitHub 凭证与限流记录，翻页期间沿用同一客户端。
    let client = http::agent();
    let mut packages = Vec::new();
    for page in 1.. {
        let url = source.github()?.releases(&source.repo, page)?;
        let mut response = request_full_body(&client, url.as_str())?;
        let releases: Vec<Release> = serde_json::from_slice(&http::read_body(response.body_mut(), PAGE_LIMIT)?)?;
        packages.extend(releases.into_iter().filter_map(|release| release.package(source)).map(|package| package.row));
        if !next_page(response.headers()) {
            break;
        }
    }
    // GitHub 默认按创建时间分页，最终列表与本地缓存都按发布时间排序。
    packages.sort_unstable_by(|a, b| {
        b.version.published_at.cmp(&a.version.published_at).then_with(|| b.version.version.cmp(&a.version.version))
    });
    Ok(packages)
}

/// 把指定标签的可安装附件冻结，后续传输不再查询发行列表。
pub(super) fn release(source: PackageSource, tag: &str) -> io::Result<PackagePlan> {
    // 只查询选定标签，不重扫全部发行，也不取最新版本替代。
    let url = source.github()?.release(&source.repo, tag)?;
    let mut response = request_full_body(&http::agent(), url.as_str())?;
    // API 与缓存共用精确标签，不能因重定向解析到另一个版本。
    let release: Release = serde_json::from_slice(&http::read_body(response.body_mut(), PAGE_LIMIT)?)?;
    freeze(source, tag, release)
}

fn freeze(source: PackageSource, tag: &str, release: Release) -> io::Result<PackagePlan> {
    if release.tag_name != tag {
        return Err(invalid("GitHub 返回的发行标签与请求不符。"));
    }
    let package = release
        .package(&source)
        .filter(|p| p.row.downloadable == Some(true))
        .ok_or_else(|| invalid(format!("{} {tag} 没有可安装的发行附件。", source.id)))?;
    let download_url = Some(source.github()?.download_url.clone());
    let plan = PackagePlan {
        source: source.id,
        repo: source.repo,
        version: package.row.version.version,
        download_url,
        runtime_sha256: None,
        asset_pattern: package.asset_pattern,
        published_at: package.row.version.published_at,
        zip: package.zip.into_attachment()?,
        manifest: package.manifest.map(Asset::into_attachment).transpose()?,
    };
    plan.validate(&plan.source, tag)?;
    Ok(plan)
}

// 用本地发行 JSON 覆盖解析、匹配与计划冻结，不向公共仓库发起测试请求。
#[cfg(test)]
pub(super) fn freeze_fixture(source: PackageSource, tag: &str, release: serde_json::Value) -> io::Result<PackagePlan> {
    freeze(source, tag, serde_json::from_value(release)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_prerelease_packages_but_requires_library_manifest() {
        // 即使低优先级的已上传候选在响应中排在前面，也应选活动清单的首选模式。
        let mut source = PackageSource {
            id: LIBRARY.into(),
            repo: "Example/Library".into(),
            patterns: vec!["LIB-{tag}.zip".into(), "ALT-{tag}.zip".into()],
            pinned: None,
            urls: Some(crate::server::migoto::sources::legacy().unwrap().clone()),
        };
        let json = r#"{
            "tag_name":"v1.0-beta+2", "draft":false, "prerelease":true,
            "published_at":"2026-01-01T00:00:00Z", "assets":[
                {"name":"some-other.zip","size":123,"state":"uploaded"},
                {"name":"ALT-v1.0-beta+2.zip","size":84,"state":"uploaded"},
                {"name":"LIB-v1.0-beta+2.zip","size":42,"state":"uploaded"}
            ]}"#;
        let select = |source: &PackageSource| serde_json::from_str::<Release>(json).unwrap().package(source).unwrap();
        let package = select(&source);
        // 通用导入器可以单用 ZIP；核心库必须另外提供签名清单。
        assert_eq!(package.row.downloadable, Some(false));
        assert_eq!(package.row.version.size, 42);
        source.id = "gimi".into();
        assert_eq!(select(&source).row.downloadable, Some(true));
        assert!(!valid_tag("../../escape"));
    }

    #[test]
    fn accepts_only_the_exact_case_of_the_zzmidx12_release_asset() {
        let source = PackageSource {
            id: "zzmidx12".into(),
            repo: "StarBobis/ZZMIDX12-Package".into(),
            patterns: vec!["ZZMIDX12-Package-{tag}.zip".into()],
            pinned: None,
            urls: Some(crate::server::migoto::sources::legacy().unwrap().clone()),
        };
        let metadata = r#"{
            "tag_name":"V0.1.0", "draft":false, "published_at":"2026-01-01T00:00:00Z", "assets":[
                {"name":"ZZMIDX12-Package-v0.1.0.zip","size":1,"state":"uploaded"},
                {"name":"ZZMIDX12-Package-V0.1.0.zip","size":42,"state":"uploaded"}
            ]}"#;
        let package = serde_json::from_str::<Release>(metadata).unwrap().package(&source).unwrap();
        assert_eq!(package.row.downloadable, Some(true));
        assert_eq!(package.row.version.version, "V0.1.0");
        assert_eq!(package.zip.name, "ZZMIDX12-Package-V0.1.0.zip");
    }

    #[test]
    fn configured_index_tag_and_both_assets_keep_the_selected_mirror() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        use super::super::tests::{manifest, write_manifest};
        let path = manifest(root.path())?;
        let config = r#"[github_releases]
releases_url = "https://index.example/list/{repo}"
release_url = "https://index.example/detail/{tag}/{repo}"
download_url = "https://cdn.example/artifacts/{tag}/{repo}/{name}"
[[sources]]
id = "xxmi-libs"
name = "Library"
repo = "Studio/Mods"
provider = "github_releases"
[sources.assets]
x86_64 = ["Core-{tag}.zip"]"#;
        write_manifest(&path, config)?;
        let (_, selected) = super::super::requested_install(root.path(), LIBRARY, "v1")?;
        assert_eq!(selected.github()?.releases(&selected.repo, 2)?.as_str(), "https://index.example/list/Studio/Mods?per_page=100&page=2");
        assert_eq!(selected.github()?.release(&selected.repo, "v1")?.as_str(), "https://index.example/detail/v1/Studio/Mods");
        // 活动清单和上游响应都不能事后为同一任务更换附件站点。
        write_manifest(&path, config.replace("cdn.example", "next.example"))?;
        let release = serde_json::from_value(serde_json::json!({
            "tag_name":"v1","draft":false,"published_at":"2026-01-01","assets":[
                {"name":"Core-v1.zip","size":42,"state":"uploaded","browser_download_url":"https://unselected.example/wrong"},
                {"name":"Manifest.json","size":8,"state":"uploaded"}]
        }))?;
        let plan = freeze(selected, "v1", release)?;
        for (index, name) in ["Core-v1.zip", MANIFEST].into_iter().enumerate() {
            let spec = plan.spec(index, root.path().join(name))?;
            assert_eq!(spec.sources, [format!("https://cdn.example/artifacts/v1/Studio/Mods/{name}")]);
        }
        for bad in ["http://cdn.example/{repo}/{tag}/{name}", "https://{repo}.example/{tag}/{name}", "https://cdn.example/{repo}/{name}"] {
            write_manifest(&path, config.replace("https://cdn.example/artifacts/{tag}/{repo}/{name}", bad))?;
            assert!(super::super::requested_install(root.path(), LIBRARY, "v1").is_err());
        }
        Ok(())
    }

    #[test]
    fn follows_only_next_link_relation() {
        use ureq::http::HeaderValue;

        // 页码可能出现在仓库 ID 路径中，翻页判断不能依赖 URL 的拼写。
        let mut headers = HeaderMap::new();
        let next = concat!(
            "<https://api.github.com/repositories/1/releases?page=2>; rel=\"next\", ",
            "<https://api.github.com/repositories/1/releases?page=3>; rel=\"last\"",
        );
        let previous = r#"<https://api.github.com/repositories/1/releases?page=1>; rel="prev""#;
        // 最后一页即使有上一页链接，也不能继续生成请求。
        for (link, expected) in [(next, true), (previous, false)] {
            headers.insert("link", HeaderValue::from_static(link));
            assert_eq!(next_page(&headers), expected);
        }
    }
}
