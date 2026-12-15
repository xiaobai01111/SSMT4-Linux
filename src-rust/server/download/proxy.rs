//! 下载服务启动时读取一次环境。配置和任务只保存用户明确选择的设置，不记录环境中的地址或认证信息。

use super::super::config::Settings;
use super::transport::TransferError;
use std::{io, net::IpAddr, sync::Arc};
use ureq::{Proxy, ProxyProtocol};
use url::{Host, Url};

pub(super) const KEY: &str = "download_proxy";

/// 升级前的全局配置没有代理键，按系统模式读取即可，无需迁移。
pub(super) fn preference(settings: &Settings) -> io::Result<&str> {
    let selected = settings.get(KEY);
    validate(selected.map_or("system", String::as_str))
}

// 手填地址会经过命令行和全局配置，禁止携带身份信息、路径、查询串和片段。
pub(super) fn validate(value: &str) -> io::Result<&str> {
    if matches!(value, "system" | "direct") {
        return Ok(value);
    }
    let invalid = || super::invalid("下载代理必须是无认证信息的 HTTP 或 HTTPS 代理地址");
    let (_, address) = value.split_once("://").ok_or_else(invalid)?;
    let authority = address.strip_suffix('/').unwrap_or(address);
    if value.len() > 512 || !authority.bytes().all(|b| b.is_ascii_alphanumeric() || b".-_:[]".contains(&b)) {
        return Err(invalid());
    }
    // URL 解析器验证域名、IPv6 和端口范围，传输库再确认代理协议。
    Url::parse(value).map_err(|_| invalid())?;
    parse(value).map_err(|_| invalid())?;
    Ok(value)
}

// 错误按协议保留到请求时报告，避免一个协议的配置错误阻断其他协议或本地缓存。
type Route = Result<Option<Proxy>, &'static str>;

fn parse(value: &str) -> Route {
    // 环境变量可能含有认证信息，出错时不回显解析器输入。
    let invalid = "下载代理地址无效，请检查下载配置或系统环境代理";
    let proxy = Proxy::new(value).map_err(|_| invalid)?;
    if !matches!(proxy.protocol(), ProxyProtocol::Http | ProxyProtocol::Https) {
        return Err("下载仅支持 HTTP 或 HTTPS 代理，请在下载配置中选择其他代理或直连");
    }
    if proxy.host().is_empty() || proxy.port() == 0 {
        return Err(invalid);
    }
    Ok(Some(proxy))
}

#[derive(Clone)]
pub(super) struct Routes {
    http: Route,
    https: Route,
    // 同一服务的全部并发任务共享同一份排除列表。
    bypass: Arc<[String]>,
}

impl Routes {
    pub(super) fn new(choice: &str) -> Self {
        if choice == "system" {
            return Self::environment(|key| std::env::var(key).ok());
        }
        let route = if choice == "direct" { Ok(None) } else { parse(choice) };
        Self { http: route.clone(), https: route, bypass: Arc::default() }
    }

    // 按目标协议选用代理，专用变量优先于 ALL_PROXY。空值视为未设置。
    fn environment(read: impl Fn(&str) -> Option<String>) -> Self {
        let nonempty = |key: &str| read(key).filter(|s| !s.trim().is_empty());
        let lookup = |key: &str| nonempty(key).or_else(|| nonempty(&key.to_ascii_lowercase()));
        let fallback = lookup("ALL_PROXY");
        let route = |key| lookup(key).as_ref().or(fallback.as_ref()).map_or(Ok(None), |s| parse(s.trim()));
        let bypass = bypass_rules(lookup("NO_PROXY").as_deref().unwrap_or_default());
        Self { http: route("HTTP_PROXY"), https: route("HTTPS_PROXY"), bypass }
    }

    // 逐跳检查，包括重定向到附件主机和断点续传重新打开的 URL。
    pub(super) fn for_url(&self, url: &Url) -> Result<Option<Proxy>, TransferError> {
        if local(url) || self.bypass.iter().any(|rule| matches_host(rule, url)) {
            return Ok(None);
        }
        let route = if url.scheme() == "https" { &self.https } else { &self.http };
        route.clone().map_err(TransferError::Proxy)
    }
}

// 只在启动时整理逗号分隔的例外列表，保留协议无关的域名与端口规则。
fn bypass_rules(value: &str) -> Arc<[String]> {
    value.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_ascii_lowercase).collect()
}

// 即使没有 NO_PROXY，本机回环和映射到 IPv6 的回环地址也始终直连。
fn local(url: &Url) -> bool {
    match url.host() {
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => IpAddr::V6(ip).to_canonical().is_loopback(),
        Some(Host::Domain(host)) => domain_matches(host.trim_end_matches('.'), "localhost"),
        None => false,
    }
}

// NO_PROXY 可限定端口。裸 IPv6 地址中的最后一段不是端口，带端口时须加方括号。
fn matches_host(rule: &str, url: &Url) -> bool {
    match rule.rsplit_once(':') {
        Some((name, port)) if !name.contains(':') || name.ends_with(']') => {
            port.parse::<u16>().ok() == url.port_or_known_default() && matches_name(name, url)
        }
        _ => matches_name(rule, url),
    }
}

fn matches_name(rule: &str, url: &Url) -> bool {
    if rule == "*" {
        return true;
    }
    if let Some(domain) = url.domain() {
        return domain_matches(domain.trim_end_matches('.'), rule.trim_start_matches("*.").trim_matches('.'));
    }
    let target = url.host_str().unwrap_or_default();
    matches_ip(target.trim_matches(['[', ']']), rule)
}

// 域名后缀须从完整标签开始，避免 example.org 命中 badexample.org。
fn domain_matches(host: &str, rule: &str) -> bool {
    host == rule || host.strip_suffix(rule).is_some_and(|prefix| prefix.ends_with('.'))
}

// IP 网段只匹配 URL 中的字面地址，绝不为决定是否走代理而提前解析远端域名。
fn matches_ip(target: &str, rule: &str) -> bool {
    let (base, mask) = match rule.split_once('/') {
        Some((ip, bits)) => (ip, bits.parse::<u32>().ok()),
        None => return target == rule.trim_matches(['[', ']']),
    };
    // 异或结果前导零的数量即公共前缀位数，超出地址位宽的掩码不会匹配。
    match (target.parse::<IpAddr>(), base.parse::<IpAddr>(), mask) {
        (Ok(IpAddr::V4(ip)), Ok(IpAddr::V4(net)), Some(bits)) => (ip.to_bits() ^ net.to_bits()).leading_zeros() >= bits,
        (Ok(IpAddr::V6(ip)), Ok(IpAddr::V6(net)), Some(bits)) => (ip.to_bits() ^ net.to_bits()).leading_zeros() >= bits,
        _ => false,
    }
}

#[cfg(test)]
mod tests;
