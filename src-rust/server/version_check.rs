//! 程序版本取自运行的二进制，各个发布源从独立的 TOML 读取。

use super::{
    http,
    source_catalog::{Catalog, https, program_sources},
};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{cmp::Ordering, ffi::OsString, io};
use ureq::Agent;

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
        let url = https(&self.release_url)?;
        let page = https(&self.page_url)?;
        // 每次都向上游验证标签；返回 404 的新仓库仍显示尚无可见发布。
        let tag = match http::field(agent, url.as_str(), &self.tag_pointer) {
            Err(ureq::Error::StatusCode(404)) => return Ok(json!({"status":"unavailable"})),
            result => result.map_err(io::Error::other)?,
        };
        let status = relation(local, &tag, self.tag_prefix.as_deref());
        Ok(json!({"tag": tag, "status": status, "page": page.as_str()}))
    }
}

// 工作树声明的是候选版本，而非当前二进制的版本；不解释 sources 中的网络端点。
fn worktree_source(catalog: &Catalog, local: &Version, check: bool) -> io::Result<Value> {
    #[derive(Deserialize)]
    struct Manifest {
        version: String,
    }

    let Manifest { version } = catalog.parse()?;
    // 发布标签允许前缀，清单顶层只接受完整的 SemVer 字符串。
    let candidate = Version::parse(&version).map_err(|e| io::Error::other(format!("程序来源版本无效 {}：{e}", catalog.path.display())))?;
    let mut source = json!({"name": "SSMT4-Linux"});
    if check {
        // 本地候选没有授权发布页，即便它比开发构建新也不生成链接。
        source["release"] = json!({"tag": version, "status": status(local, &candidate)});
    }
    Ok(source)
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
    let worktree = crate::development_resources();
    let catalog = worktree.map_or_else(|| program_sources(action == "edit"), Catalog::worktree)?;
    if action == "edit" {
        return Ok(serde_json::to_writer(out, &catalog.path)?);
    }
    let version = env!("SSMT4_VERSION");
    let local = Version::parse(version).map_err(io::Error::other)?;
    if worktree.is_some() {
        let source = worktree_source(&catalog, &local, action == "check")?;
        let report = json!({
            "local": version, "configuration": catalog.path, "worktree": true, "sources": [source]
        });
        return Ok(serde_json::to_writer(out, &report)?);
    }
    let client = http::agent();
    // 普通读取无需联网；每个来源独立报告失败，保留其他仓库的检测结果。
    let mut sources = Vec::new();
    for source in catalog.entries::<Source>()? {
        sources.push(source.report(&client, &local, action == "check"));
    }
    let report = json!({"local":version,"configuration":catalog.path,"sources":sources});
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

    #[test]
    fn checkout_requires_a_top_level_semver_string() -> io::Result<()> {
        let local = Version::parse("1.9.0").map_err(io::Error::other)?;
        // 旧配置格式和嵌套同名字段都不能被当作本地发布版本。
        for input in ["version = 1", "version = 'v1.9.0'", "[Release]\nversion = '1.9.0'"] {
            let catalog = Catalog { path: "/checkout/resource/SSMT4-Linux/sources.toml".into(), bytes: input.as_bytes().to_vec() };
            // 编辑器和错误信息指向同一个原件，修复时不会误改生产副本。
            let error = worktree_source(&catalog, &local, true).unwrap_err();
            assert!(error.to_string().contains(catalog.path.to_str().unwrap()));
        }
        Ok(())
    }
}
