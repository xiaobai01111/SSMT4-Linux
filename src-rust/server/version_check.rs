//! 运行版本取自二进制，工作树版本取自主仓 .version，远端标签取自配置的发布源。

mod github;
mod window;

use super::{
    http,
    source_catalog::{Catalog, https, program_sources, worktree_program_sources, worktree_version_file},
};
use crate::project_version;
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cmp::Ordering, ffi::OsString, io, path::Path};
use ureq::{Agent, Body, http::Response};
use url::Url;

#[derive(Deserialize)]
pub(super) struct Source {
    // 名称用于展示，发布接口和供用户下载的网页可位于不同主机。
    name: String,
    release_url: String,
    // 支持标签带产品前缀的发布；比较时保留上游原标签用于展示。
    tag_prefix: Option<String>,
    tag_pointer: String,
    page_url: String,
}

fn published_version(tag: &str, prefix: Option<&str>) -> Option<Version> {
    let stripped = prefix.and_then(|prefix| tag.strip_prefix(prefix)).unwrap_or(tag);
    let version = Version::parse(stripped.strip_prefix('v').unwrap_or(stripped));
    // 发布名不一定是版本号；不可比较时继续展示原始标签，而不是让整个来源报错。
    version.ok()
}

fn status(local: &Version, candidate: &Version) -> &'static str {
    // 构建元数据只用于识别构建，同一语义版本不会被误报为升级。
    match candidate.cmp_precedence(local) {
        Ordering::Greater => "update",
        Ordering::Equal => "current",
        Ordering::Less => "local_newer",
    }
}

impl Source {
    pub(super) fn validate(&self) -> io::Result<()> {
        if self.name.trim().is_empty() || !self.tag_pointer.starts_with('/') {
            return Err(io::Error::other("程序来源缺少名称或标签 JSON Pointer"));
        }
        https(&self.release_url)?;
        https(&self.page_url)?;
        Ok(())
    }

    fn report(&self, client: &Agent, local: &Version, action: &str) -> Value {
        let mut item = json!({"name": self.name});
        if matches!(action, "check" | "check-preview") {
            // 单个来源的网络或 JSON 错误不会影响其他来源。
            item["release"] = self
                .resolve(
                    (local, action == "check-preview"),
                    |url, pointer| http::field(client, url.as_str(), pointer),
                    |url| github::fetch_page(client, url),
                )
                .unwrap_or_else(|e| json!({"error":e.to_string()}));
        }
        item
    }

    fn resolve(
        &self,
        (local, include_prereleases): (&Version, bool),
        field: impl FnOnce(&Url, &str) -> Result<String, ureq::Error>,
        fetch_page: impl FnMut(&Url) -> io::Result<Response<Body>>,
    ) -> io::Result<Value> {
        let url = https(&self.release_url)?;
        let page = https(&self.page_url)?;
        // 即使来源不支持开发版，也先验证发布页和来源地址的授权范围。
        let release = if include_prereleases {
            let Some(list) = github::list_url(&url) else {
                return Ok(json!({"status": "preview_unsupported"}));
            };
            self.list(list, true, fetch_page)?
        } else {
            self.latest(&url, field, fetch_page)?
        };
        Ok(Self::release_report(release, (local, include_prereleases), &page))
    }

    fn latest(
        &self,
        url: &Url,
        field: impl FnOnce(&Url, &str) -> Result<String, ureq::Error>,
        fetch: impl FnMut(&Url) -> io::Result<Response<Body>>,
    ) -> io::Result<Option<github::Release>> {
        match field(url, &self.tag_pointer) {
            // 自定义镜像的 404 不是存在开发版的证据，只对官方 latest 尝试列表。
            Err(error @ ureq::Error::StatusCode(404)) => {
                let list = github::list_url(url).ok_or_else(|| io::Error::other(error))?;
                self.list(list, false, fetch)
            }
            result => {
                let tag = result.map_err(io::Error::other)?;
                Ok(Some(github::Release { version: published_version(&tag, self.tag_prefix.as_deref()), tag, prerelease: false }))
            }
        }
    }

    fn release_report(release: Option<github::Release>, (local, include_prereleases): (&Version, bool), page: &Url) -> Value {
        let Some(release) = release else {
            return json!({"status": "unavailable"});
        };
        if release.prerelease && !include_prereleases {
            return json!({"tag": release.tag, "status": "prerelease_only"});
        }
        // 非 SemVer 标签只表示版本关系未知。
        let status = release.version.as_ref().map_or("unknown", |version| status(local, version));
        let mut report = json!({"tag": release.tag, "status": status, "page": page.as_str()});
        if release.prerelease {
            report["prerelease"] = json!(true);
        }
        report
    }
}

#[derive(Deserialize)]
struct Manifest {
    #[serde(deserialize_with = "project_version::deserialize_semver")]
    version: Version,
}

fn worktree_report(path: &Path, (local, version): (&Version, &Version), check: bool) -> Value {
    let mut source = json!({"name": "SSMT4-Linux"});
    if check {
        // 本地候选没有授权发布页，即便它比开发构建新也不生成链接。
        source["release"] = json!({"tag": version.to_string(), "status": status(local, version)});
    }
    json!({
        "local": env!("SSMT4_VERSION"), "build": crate::BUILD_ID, "configuration": path, "worktree": true, "sources": [source]
    })
}

pub fn program_version(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    let [action] = args else {
        return Err(io::Error::other("程序版本命令需要一个动作"));
    };
    let action = action.to_str().unwrap_or_default();
    if !matches!(action, "edit" | "read" | "check" | "check-preview") {
        return Err(io::Error::other("程序版本命令无效"));
    }
    let local = Version::parse(env!("SSMT4_VERSION")).map_err(io::Error::other)?;
    let report = if let Some(resources) = crate::development_resources() {
        development_report(resources, &local, action)?
    } else {
        let catalog = program_sources(action == "edit")?;
        catalog_report(catalog, None, (&local, action))?
    };
    // 普通 CLI 直接返回原报告。桌面通道另附本窗口可转交的能力和诊断。
    let reply = window::reply(action, report)?;
    Ok(serde_json::to_writer(out, &reply)?)
}

// 工作树默认离线；只有开发版检测才使用这棵资源树内的发布源。
fn development_report(resources: &Path, local: &Version, action: &str) -> io::Result<Value> {
    let (path, bytes) = worktree_version_file(resources)?;
    if action == "edit" {
        // 允许修正格式损坏的 .version，不先解码，也不创建业务配置。
        return Ok(serde_json::to_value(path)?);
    }
    let Manifest { version } = project_version::decode(&path, &bytes)?;
    if action != "check-preview" {
        return Ok(worktree_report(&path, (local, &version), action == "check"));
    }
    // 远端同项目工作树版本比较，不误报高于开发二进制占位版本的所有发行版。
    catalog_report(worktree_program_sources(resources)?, Some(&path), (&version, action))
}

// 宿主索引来自配置的原始顺序；失败的镜像仍占原位置，供后续打开正确的发布页。
fn catalog_report(catalog: Catalog, worktree: Option<&Path>, (local, action): (&Version, &str)) -> io::Result<Value> {
    if action == "edit" {
        // 编辑返回的是实际配置路径，不需要请求网络。
        return Ok(serde_json::to_value(catalog.path)?);
    }
    let client = http::agent();
    // 普通读取无需联网；每个来源独立报告失败，保留其他仓库的检测结果。
    let sources: Vec<_> = catalog.entries::<Source>()?.into_iter().map(|source| source.report(&client, local, action)).collect();
    let configuration = worktree.unwrap_or(&catalog.path);
    // 工作树仍显示 .version 的位置，不能让联网检查切换编辑目标。
    let mut report = json!({"local":local.to_string(),"build":crate::BUILD_ID,"configuration":configuration,"sources":sources});
    if action == "check-preview" {
        report["includePrereleases"] = json!(true);
    }
    if worktree.is_some() {
        report["worktree"] = json!(true);
    }
    Ok(report)
}

#[cfg(test)]
mod release_tests;
