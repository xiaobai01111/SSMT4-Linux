//! 资源清单只指定服务路径；接收凭据的主机仍由应用固定。
//! 模板不接收查询或片段，以免与下载签名和文件选择参数混用。

use super::super::endpoint::{clean_https, endpoint};
use super::invalid;
use serde::Deserialize;
use std::io;
use url::Url;

const API_HOST: &str = "api.nexusmods.com";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct Config {
    pub search_url: String,
    pub details_url: String,
    // 文件组端点使用详情返回的全局 Mod ID，而不是网页上的游戏内编号。
    pub files_url: String,
    // 版本列表使用文件组 ID；下载使用版本自身的游戏内编号。
    pub versions_url: String,
    pub download_url: String,
    pub website_url: String,
    pub download_hosts: Vec<String>,
}

impl Config {
    pub(in super::super) fn validate(&self) -> io::Result<()> {
        // 在资源激活时检查全部模板，不能只验证这次会用到的端点。
        for (template, slots) in [
            (&self.search_url, &[][..]),
            (&self.details_url, &[("{game}", "example"), ("{item}", "1")]),
            (&self.files_url, &[("{item}", "1")]),
            (&self.versions_url, &[("{file}", "1")]),
            (&self.download_url, &[("{game}", "example"), ("{file}", "1")]),
        ] {
            if !api_origin(&endpoint(template, slots)?) {
                return Err(invalid("Nexus Mods API 入口必须使用官方 HTTPS 主机。"));
            }
        }
        endpoint(&self.website_url, &[("{game}", "example"), ("{item}", "1")])?;
        if self.download_hosts.is_empty() || !self.download_hosts.iter().all(|rule| valid_rule(rule)) {
            return Err(invalid("Nexus Mods 下载主机必须是完整 DNS 名称或 *.后缀。"));
        }
        Ok(())
    }

    pub(super) fn allows_download(&self, url: &Url) -> bool {
        // 即使通配规则覆盖 API 主机，也不让 CDN 请求重新进入凭据入口。
        clean_https(url)
            && !api_origin(url)
            && url.host_str().is_some_and(|host| self.download_hosts.iter().any(|rule| host_matches(host, rule)))
    }
}

pub(super) fn api_origin(url: &Url) -> bool {
    clean_https(url) && url.host_str() == Some(API_HOST)
}

// 规则至少有两级 DNS 标签，末级必须含字母，故 IP 和全局通配符不能进入清单。
fn valid_rule(rule: &str) -> bool {
    let name = rule.strip_prefix("*.").unwrap_or(rule);
    let has_tld = name.rsplit_once('.').is_some_and(|(_, tld)| tld.bytes().any(|c| c.is_ascii_alphabetic()));
    name.len() <= 253 && has_tld && name.split('.').all(dns_label)
}

fn dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
}

fn host_matches(host: &str, rule: &str) -> bool {
    let Some(suffix) = rule.strip_prefix("*.") else {
        return host.eq_ignore_ascii_case(rule);
    };
    // 通配符匹配整个子域，不匹配后缀自身，也不匹配拼接出的同尾主机。
    let start = host.len().saturating_sub(suffix.len());
    let host = host.as_bytes();
    start > 1 && host[start - 1] == b'.' && host[start..].eq_ignore_ascii_case(suffix.as_bytes())
}

// 游戏域名来自资源映射；必须始终能嵌入单个路径段。
pub(in crate::server::migoto) fn check_game(game: &str) -> io::Result<()> {
    if game.is_empty() || game.len() > 64 || !game.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_')) {
        return Err(invalid("Nexus Mods 游戏域名无效。"));
    }
    Ok(())
}
