//! GitHub 与 Forgejo 共用发布附件字段，归档和校验摘要绑定到同一附件。
//! 清单可以暂存缺少摘要的包，安装前必须取得上游为该包发布的摘要。

use super::{
    config::Source,
    remote::{Fetch, https_url},
};
use crate::server::proton::{
    checksum::Checksum,
    model::{Download, Release, Version},
};
use serde::Deserialize;
use std::{io, str};

const CHECKSUM_LIMIT: u64 = 16 * 1024;

#[derive(Deserialize)]
pub(super) struct Published {
    pub id: u64,
    pub(super) tag_name: String,
    pub(super) draft: bool,
    pub(super) prerelease: bool,
    // 某些发布未记录时间，交给界面显示为未知。
    pub(super) published_at: Option<String>,
    pub(super) assets: Vec<Asset>,
}

#[derive(Deserialize)]
pub(super) struct Asset {
    pub(super) id: u64,
    pub(super) name: String,
    pub(super) browser_download_url: String,
    pub(super) size: u64,
    // 较新的 GitHub 响应直接附带带算法前缀的摘要。
    pub(super) digest: Option<String>,
}

pub(super) struct Package<'a> {
    release: &'a Published,
    asset: &'a Asset,
}

impl Published {
    pub fn package(&self, patterns: &[String], prefix: &str) -> Option<Package<'_>> {
        // 可选公开的预发布版。草稿及没有匹配包名的发布不会进入清单。
        if self.draft {
            return None;
        }
        // 部分上游标签带前缀，资产名只保留版本数字。
        let version = self.tag_name.strip_prefix(prefix).unwrap_or(&self.tag_name);
        let asset = patterns.iter().find_map(|pattern| {
            let name = pattern.replace("{tag}", &self.tag_name).replace("{version}", version);
            self.named(&name)
        })?;
        Some(Package { release: self, asset })
    }

    fn named(&self, name: &str) -> Option<&Asset> {
        // 保持既有匹配方式，同名附件取响应中的最后一条。
        self.assets.iter().rev().find(|asset| asset.name == name)
    }
}

impl Package<'_> {
    pub fn name(&self) -> &str {
        &self.asset.name
    }

    pub fn version(&self, source: &Source, arch: &str) -> Version {
        // 同一发布的多个变体可以各自安装。上游重传同名包时也会分配新附件 ID。
        Version {
            id: format!("{}.{}.{}", source.id, self.release.id, self.asset.id),
            version: self.release.tag_name.clone(),
            arch: arch.to_owned(),
            source: source.name().to_owned(),
            family_id: Some(source.id.clone()),
            size: self.asset.size,
            published: self.release.published_at.clone().unwrap_or_default(),
            prerelease: self.release.prerelease,
            download: None,
        }
    }

    pub fn download(&self) -> io::Result<Download> {
        // 固定摘要宽度，防止将带 SHA-256 标记的其他摘要交给下载器。
        let checksum = self
            .asset
            .digest
            .as_deref()
            .and_then(|value| value.strip_prefix("sha256:"))
            .filter(|value| value.len() == 64)
            .and_then(|value| Checksum::try_from(value.to_owned()).ok());
        // 缓存上游发布中的原始归档地址，跳转和包体交给下载器。
        let url = self.asset.browser_download_url.clone();
        https_url(&url)?;
        Ok(Download { url, checksum })
    }

    pub fn listed(&self, source: &Source, arch: &str) -> io::Result<Option<Version>> {
        let download = self.download()?;
        // 只筛选启用了来源校验资料要求的清单，兼容原有 GitLab 文件 API。
        if source.require_checksum() && download.checksum.is_none() && self.checksum_asset().is_err() {
            return Ok(None);
        }
        let mut version = self.version(source, arch);
        version.download = Some(download);
        Ok(Some(version))
    }

    pub fn resolve(&self, info: Version, fetch: &Fetch<'_>) -> io::Result<Release> {
        let download = self.download()?;
        // 优先使用内联摘要，只为缺少有效摘要的包访问独立校验文件。
        let checksum = match download.checksum {
            Some(checksum) => checksum,
            None => self.checksum(fetch)?,
        };
        Ok(Release { info, url: download.url, checksum })
    }

    fn checksum(&self, fetch: &Fetch<'_>) -> io::Result<Checksum> {
        let name = &self.asset.name;
        let (sidecar, width) = self.checksum_asset()?;
        let url = https_url(&sidecar.browser_download_url)?;
        let response = fetch(&url, CHECKSUM_LIMIT)?;
        let text = str::from_utf8(&response.body).map_err(io::Error::other)?;
        // 同一个校验文件可能列出多份归档，必须对上所选安装包的完整名字。
        text.lines()
            .find_map(|line| checksum_line(line.trim(), name, width))
            .ok_or_else(|| io::Error::other("上游校验文件未列出选中的安装包"))
    }

    fn checksum_asset(&self) -> io::Result<(&Asset, usize)> {
        let name = self.asset.name.as_str();
        let stem = name.rsplit_once(".tar.").map_or(name, |(stem, _)| stem);
        // 优先 SHA-256，其次 SHA-512。同一发布的汇总文件也必须命中所选包名。
        for (suffix, shared, width) in [(".sha256sum", "sha256sums", 64), (".sha512sum", "sha512sums", 128)] {
            let found = self
                .release
                .named(&format!("{stem}{suffix}"))
                .or_else(|| self.release.named(&format!("{name}{suffix}")))
                .or_else(|| self.release.named(shared));
            if let Some(asset) = found {
                return Ok((asset, width));
            }
        }
        Err(io::Error::other("上游安装包缺少校验摘要"))
    }
}

fn checksum_line(line: &str, name: &str, width: usize) -> Option<Checksum> {
    let (digest, file) = line.split_once(char::is_whitespace)?;
    let file = file.trim_start();
    // sha*sum 用星号标记二进制模式，也允许带 ./ 的相对文件名。
    let file = file.strip_prefix('*').unwrap_or(file);
    let file = file.strip_prefix("./").unwrap_or(file);
    if digest.len() != width || file != name {
        return None;
    }
    Checksum::try_from(digest.to_owned()).ok()
}
