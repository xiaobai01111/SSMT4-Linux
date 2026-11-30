//! 发布元数据和校验文件共用短时 HTTPS 请求，归档包由下载服务接管。

use super::network::agent;
use crate::server::http::read_body;
use std::io;
use ureq::{
    Agent,
    http::{HeaderMap, header},
};
use url::Url;

pub(super) const RELEASE_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) struct Reply {
    pub body: Vec<u8>,
    pub last_page: bool,
}

// 查询逻辑只关心正文和分页状态，测试可以直接提供上游响应。
pub(super) type Fetch<'a> = dyn Fn(&Url, u64) -> io::Result<Reply> + Sync + 'a;

pub(super) fn client() -> impl Fn(&Url, u64) -> io::Result<Reply> + Sync {
    // 同次刷新共享连接池。HTTPS 限制同样适用于重定向。
    let agent = agent();
    move |url, limit| request_reply(&agent, url, limit)
}

// 文件元数据用 HEAD 获取，无需为获取校验值再传输一次归档。
pub(super) fn metadata(url: &Url) -> io::Result<HeaderMap> {
    let response = agent().head(url.as_str()).call().map_err(io::Error::other)?;
    Ok(response.into_parts().0.headers)
}

fn request_reply(agent: &Agent, url: &Url, limit: u64) -> io::Result<Reply> {
    let mut response = agent.get(url.as_str()).call().map_err(io::Error::other)?;
    let links = response.headers().get_all(header::LINK);
    // 缺少 Link 时继续翻页，部分 Forgejo 实例会限制实际页长且不发分页头。
    let last_page =
        links.iter().next().is_some() && !links.iter().filter_map(|value| value.to_str().ok()).any(|value| value.contains("rel=\"next\""));
    // 正文读取可能把 ureq 的超时装进 io::Error；还原类型后才交给任务的重试裁决。
    let body = read_body(response.body_mut(), limit).map_err(|error| io::Error::other(ureq::Error::from(error)))?;
    Ok(Reply { body, last_page })
}

pub(super) fn https_url(address: &str) -> io::Result<Url> {
    let (scheme, location) = address.split_once("://").ok_or_else(|| io::Error::other("上游地址无效"))?;
    let authority = location.split(['/', '?', '#']).next().unwrap_or_default();
    // 要求显式的 HTTPS 主机，连空账号也不能写入地址。
    if !scheme.eq_ignore_ascii_case("https") || authority.is_empty() || authority.contains('@') {
        return Err(io::Error::other("上游地址无效"));
    }
    let url = Url::parse(address).map_err(io::Error::other)?;
    // 安装包地址同样遵守此约定，URL 中的账号信息不进入缓存。
    if url.scheme() != "https" || !url.has_host() || !url.username().is_empty() || url.password().is_some() {
        return Err(io::Error::other("上游地址无效"));
    }
    Ok(url)
}
