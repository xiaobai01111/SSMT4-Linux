//! 归档协议与来源标识分开。特殊载荷沿用受保护的发布身份，普通导入器共享 ZIP 处理。

use super::{artifacts, invalid};
use crate::server::migoto::{Protocol, registry};
use std::io;

#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::server::migoto) enum Archive {
    Importer,
    Library,
    Proxy,
    Adapter,
    Addon,
    Installer,
}

impl Archive {
    // 已有任务与收据的 ID 是持久化身份。活动清单不能为新 ID 自选受保护的解包协议。
    pub(in crate::server::migoto) fn for_id(id: &str) -> Self {
        match id {
            _ if registry::package(id, Protocol::Importer) => Self::Library,
            _ if registry::package(id, Protocol::Proxy) => Self::Proxy,
            _ if registry::package(id, Protocol::Adapter) => Self::Adapter,
            _ if registry::package(id, Protocol::Addon) => Self::Addon,
            _ if artifacts::is_installer(id) => Self::Installer,
            _ => Self::Importer,
        }
    }

    // 仅 ZIP 的发行方按仓库与模板保护；直接安装器使用独立的字节凭据。
    pub(in crate::server::migoto) fn protected(self) -> bool {
        matches!(self, Self::Proxy | Self::Adapter | Self::Addon)
    }

    // 适配器的标签由依赖引用选定，不能据此把它当作已固定的 ZIP。
    pub(in crate::server::migoto) fn pinned(self) -> bool {
        matches!(self, Self::Proxy | Self::Addon | Self::Installer)
    }
}

// 只识别一个受限占位符。版本转换不改变发行 API 和下载 URL 中的完整标签。
fn marker(pattern: &str) -> &'static str {
    if pattern.contains("{version}") { "{version}" } else { "{tag}" }
}

pub(super) fn valid_patterns(id: &str, patterns: &[String]) -> bool {
    let kind = Archive::for_id(id);
    !patterns.is_empty()
        && patterns.iter().all(|pattern| {
            let versioned = marker(pattern) == "{version}";
            asset_pattern(pattern) && (kind == Archive::Importer || versioned == (kind == Archive::Addon))
        })
}

fn asset_pattern(pattern: &str) -> bool {
    let Some((prefix, suffix)) = pattern.split_once(marker(pattern)) else { return false };
    // 字面部分禁止路径分隔符、额外占位符及 URL 转义。
    pattern.ends_with(".zip")
        && prefix.len() + suffix.len() <= 127
        && prefix.bytes().chain(suffix.bytes()).all(|b| b.is_ascii_alphanumeric() || b"-_.+".contains(&b))
}

// 仅去掉单个小写 v，保留发行方用于区分版本的其他前缀。
fn version(tag: &str) -> &str {
    tag.strip_prefix('v').unwrap_or(tag)
}

pub(in crate::server::migoto) fn asset_name(pattern: &str, tag: &str) -> Option<String> {
    let key = marker(pattern);
    let value = if key == "{version}" { version(tag) } else { tag };
    // 不让单个 v 变成空版本后命中与标签无关的附件。
    (asset_pattern(pattern) && !value.is_empty()).then(|| pattern.replace(key, value))
}

pub(in crate::server::migoto) fn frozen_tag<'a>(
    (source, tag): (&str, &'a str),
    (name, pattern): (&str, Option<&str>),
) -> io::Result<&'a str> {
    let kind = Archive::for_id(source);
    // 固定发行按独立授权表核对完整文件名。早期普通 ZIP 只支持 {tag}。
    let Some(pattern) = pattern else {
        return Ok(if kind == Archive::Addon { version(tag) } else { tag });
    };
    if kind != Archive::Importer || marker(pattern) != "{version}" || asset_name(pattern, tag).as_deref() != Some(name) {
        return Err(invalid("3DMigoto 发行计划的附件名称与冻结模板不符。"));
    }
    Ok(version(tag))
}
