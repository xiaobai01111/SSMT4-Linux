//! 运行版本取自二进制，工作树版本取自主仓 .version，远端标签取自配置的发布源。

mod github;

use super::{
    http,
    source_catalog::{https, program_sources, worktree_version_file},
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

fn relation(local: &Version, tag: &str, prefix: Option<&str>) -> &'static str {
    // 镜像可能使用不能解析的标签：这表示版本关系未知，不表示本地已是最新。
    let stripped = tag.strip_prefix(prefix.unwrap_or("")).unwrap_or(tag);
    let Ok(remote) = Version::parse(stripped.strip_prefix('v').unwrap_or(stripped)) else {
        return "unknown";
    };
    status(local, &remote)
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

    fn report(&self, client: &Agent, local: &Version, check: bool) -> Value {
        let mut item = json!({"name": self.name});
        if check {
            // 单个镜像的网络或 JSON 错误会随该来源返回。
            item["release"] = self.latest(client, local).unwrap_or_else(|e| json!({"error":e.to_string()}));
        }
        item
    }

    fn latest(&self, agent: &Agent, local: &Version) -> io::Result<Value> {
        self.resolve(local, |url, pointer| http::field(agent, url.as_str(), pointer), |url| github::fetch_page(agent, url))
    }

    fn resolve(
        &self,
        local: &Version,
        field: impl FnOnce(&Url, &str) -> Result<String, ureq::Error>,
        fetch_page: impl FnMut(&Url) -> io::Result<Response<Body>>,
    ) -> io::Result<Value> {
        let url = https(&self.release_url)?;
        let page = https(&self.page_url)?;
        // 只有配置为 GitHub 官方 latest 接口的来源能借列表确认 404 的含义。
        let release = match field(&url, &self.tag_pointer) {
            Err(ureq::Error::StatusCode(404)) => self.github_release(&url, fetch_page)?,
            result => github::Release::Stable(result.map_err(io::Error::other)?),
        };
        Ok(match release {
            github::Release::Stable(tag) => {
                let status = relation(local, &tag, self.tag_prefix.as_deref());
                json!({"tag": tag, "status": status, "page": page.as_str()})
            }
            github::Release::Preview(tag) => json!({"tag": tag, "status": "prerelease_only"}),
            github::Release::Unavailable => json!({"status": "unavailable"}),
        })
    }

    fn github_release(&self, url: &Url, fetch_page: impl FnMut(&Url) -> io::Result<Response<Body>>) -> io::Result<github::Release> {
        let list = github::list_url(url).ok_or_else(|| io::Error::other(ureq::Error::StatusCode(404)))?;
        // 列表条目沿用来源的 JSON Pointer，不从标签拼写推测发布状态。
        github::release(list, &self.tag_pointer, fetch_page)
    }
}

fn worktree_report(resources: &Path, local: &Version, action: &str) -> io::Result<Value> {
    // 版本比较无需为工作树更新说明分配空间。
    #[derive(Deserialize)]
    struct Manifest {
        #[serde(deserialize_with = "project_version::deserialize_semver")]
        version: Version,
    }

    let (path, bytes) = worktree_version_file(resources)?;
    // 允许打开可读取但格式损坏的项目文件，维护者可修正后再检测。
    if action == "edit" {
        return Ok(json!(path));
    }
    let Manifest { version } = project_version::decode(&path, &bytes)?;
    let mut source = json!({"name": "SSMT4-Linux"});
    if action == "check" {
        // 本地候选没有授权发布页，即便它比开发构建新也不生成链接。
        source["release"] = json!({"tag": version.to_string(), "status": status(local, &version)});
    }
    Ok(json!({
        "local": env!("SSMT4_VERSION"), "build": crate::BUILD_ID, "configuration": path, "worktree": true, "sources": [source]
    }))
}

pub fn program_version(args: &[OsString], out: impl io::Write) -> io::Result<()> {
    // 仅正式发布源在用户点击检测时联网；编辑时不解析文件。
    let [action] = args else {
        return Err(io::Error::other("程序版本命令需要一个动作"));
    };
    let action = action.to_str().unwrap_or_default();
    if !matches!(action, "edit" | "read" | "check") {
        return Err(io::Error::other("程序版本命令无效"));
    }
    let version = env!("SSMT4_VERSION");
    let local = Version::parse(version).map_err(io::Error::other)?;
    if let Some(resources) = crate::development_resources() {
        return Ok(serde_json::to_writer(out, &worktree_report(resources, &local, action)?)?);
    }
    // 已安装应用只用资源清单解析可查询的发布地址，不用它确定运行版本。
    let catalog = program_sources(action == "edit")?;
    if action == "edit" {
        return Ok(serde_json::to_writer(out, &catalog.path)?);
    }
    let client = http::agent();
    // 普通读取无需联网；每个来源独立报告失败，保留其他仓库的检测结果。
    let mut sources = Vec::new();
    for source in catalog.entries::<Source>()? {
        sources.push(source.report(&client, &local, action == "check"));
    }
    let report = json!({"local":version,"build":crate::BUILD_ID,"configuration":catalog.path,"sources":sources});
    Ok(serde_json::to_writer(out, &report)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_published_versions_without_guessing_custom_tags() -> Result<(), semver::Error> {
        // 两位数字版本、构建标记和预发布版本覆盖用户实际看到的三类比较结果。
        let local = Version::parse("1.9.0")?;
        assert_eq!(relation(&local, "pkg-v1.10.0", Some("pkg-")), "update");
        assert_eq!(relation(&local, "v1.9.0+build", None), "current");
        assert_eq!(relation(&local, "1.9.0-rc.1", None), "local_newer");
        assert_eq!(relation(&local, "nightly", None), "unknown");
        Ok(())
    }
}

#[cfg(test)]
mod release_tests;
