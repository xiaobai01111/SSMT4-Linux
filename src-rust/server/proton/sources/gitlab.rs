//! GitLab 发布记录提供链接，二进制包的长度和 SHA-256 来自仓库文件 API。
//! GPLAsync 将已构建的归档保存在项目 releases 目录。

use super::{
    release::{Asset, Published},
    remote::metadata,
};
use crate::server::proton::{
    checksum::Checksum,
    model::{Release, Version},
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io;
use ureq::http::HeaderMap;
use url::Url;

#[derive(Deserialize)]
struct GitlabRelease {
    tag_name: String,
    // 使用 GitLab 的发布时间，界面与其他提供方使用同一日期字段。
    released_at: String,
    assets: Links,
}

#[derive(Deserialize)]
struct Links {
    // 只解析发布者明确添加的链接，GitLab 原生源码快照有独立字段。
    links: Vec<Link>,
}

#[derive(Deserialize)]
struct Link {
    id: u64,
    name: String,
    url: String,
}

pub(super) fn matches(url: &Url) -> bool {
    url.host_str() == Some("gitlab.com") && url.path().starts_with("/api/v4/projects/")
}

pub(super) fn parse_releases(bytes: &[u8]) -> io::Result<Vec<Published>> {
    let releases: Vec<GitlabRelease> = serde_json::from_slice(bytes)?;
    Ok(releases.into_iter().map(GitlabRelease::normalized).collect())
}

impl GitlabRelease {
    fn normalized(self) -> Published {
        // GitLab 的 release 没有数字 ID。同一项目内标签能稳定标识该发布。
        let hash = Sha256::digest(self.tag_name.as_bytes());
        let mut key = [0; 8];
        key.copy_from_slice(&hash[..8]);
        Published {
            id: u64::from_be_bytes(key),
            tag_name: self.tag_name,
            published_at: Some(self.released_at),
            draft: false,
            prerelease: false,
            assets: self.assets.links.into_iter().map(Link::normalized).collect(),
        }
    }
}

impl Link {
    fn normalized(self) -> Asset {
        // 自动生成的源码归档在 assets.sources 中，不进入二进制包列表。
        Asset { id: self.id, name: self.name, browser_download_url: self.url, size: 0, digest: None }
    }
}

pub(super) fn resolve(endpoint: Url, name: &str, mut info: Version) -> io::Result<Release> {
    let mut file = file_api(endpoint, name)?;
    file.query_pairs_mut().append_pair("ref", "HEAD");
    // 上游文件可能已下架，HEAD 失败时直接把错误交给安装流程。
    let headers = metadata(&file)?;
    let digest = field(&headers, "x-gitlab-content-sha256")?;
    let size = field(&headers, "x-gitlab-size")?;
    info.size = size.parse().map_err(io::Error::other)?;
    let commit = field(&headers, "x-gitlab-commit-id")?;
    // 固定下载引用，避免在查询摘要与下载之间默认分支更新。
    file.path_segments_mut().map_err(|()| invalid())?.push("raw");
    file.set_query(None);
    file.query_pairs_mut().append_pair("ref", commit);
    // 仓库文件摘要是 SHA-256，下载服务在发布包体前会核对它。
    let checksum = Checksum::try_from(digest.to_owned()).map_err(io::Error::other)?;
    Ok(Release { info, url: file.into(), checksum })
}

fn file_api(mut endpoint: Url, name: &str) -> io::Result<Url> {
    // 只读取同一个项目 releases 目录里的文件，附件名必须是单个分量。
    if name.is_empty() || name.contains(['/', '\\']) || matches!(name, "." | "..") {
        return Err(invalid());
    }
    let path = format!("releases/{name}");
    endpoint.path_segments_mut().map_err(|()| invalid())?.pop().extend(["repository", "files", &path]);
    Ok(endpoint)
}

// GitLab 把文件属性放进 HTTP 头，缺失或非文本均不能继续安装。
fn field<'a>(headers: &'a HeaderMap, name: &str) -> io::Result<&'a str> {
    let value = headers.get(name).and_then(|value| value.to_str().ok());
    value.ok_or_else(|| io::Error::other(format!("GitLab 文件元数据缺少 {name}")))
}

fn invalid() -> io::Error {
    io::Error::other("GitLab 仓库文件地址无效")
}
