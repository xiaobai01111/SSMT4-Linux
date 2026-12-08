//! 官方 latest 接口返回 404 时，只有同仓库的发布列表能区分预发布和无发布。

use crate::server::http;
use serde_json::Value;
use std::{io, mem};
use ureq::{
    Agent, Body,
    http::{HeaderMap, Response, StatusCode, header},
};
use url::Url;

// 列表附带说明和附件元数据；和其他 GitHub 发布列表一样逐页限制正文大小。
const PAGE_LIMIT: u64 = 16 * 1024 * 1024;

pub(super) enum Release {
    Stable(String),
    Preview(String),
    Unavailable,
}

pub(super) fn list_url(latest: &Url) -> Option<Url> {
    // 镜像、非标准端口和带参数的自定义接口不一定采用 GitHub 的 404 语义。
    if latest.host_str() != Some("api.github.com") || latest.port().is_some() || latest.query().is_some() || latest.fragment().is_some() {
        return None;
    }
    let repo = latest.path().strip_prefix("/repos/")?.strip_suffix("/releases/latest")?;
    let (owner, name) = repo.split_once('/')?;
    if !valid_segment(owner) || !valid_segment(name) {
        return None;
    }
    let mut list = latest.clone();
    list.path_segments_mut().ok()?.pop();
    Some(list)
}

fn valid_segment(segment: &str) -> bool {
    // 禁止编码后的分隔符和额外路径，不将配置改写为另一个仓库。
    !segment.is_empty() && segment.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

pub(super) fn fetch_page(agent: &Agent, url: &Url) -> io::Result<Response<Body>> {
    // 延用元数据客户端的认证和限流；列表重定向不能作为本仓库的证明。
    let request = agent.get(url.as_str()).config().max_redirects(0).build();
    request.call().map_err(io::Error::other)
}

pub(super) fn release(mut list: Url, pointer: &str, mut fetch: impl FnMut(&Url) -> io::Result<Response<Body>>) -> io::Result<Release> {
    let mut page = 1;
    let mut preview = None;
    loop {
        // Link 只表示有下页，绝不向响应提供的域名或仓库发送请求。
        list.query_pairs_mut().clear().append_pair("per_page", "100").append_pair("page", &page.to_string());
        let (entries, next) = read_page(fetch(&list)?)?;
        if entries.is_empty() && (page != 1 || next) {
            return Err(io::Error::other("GitHub 发布列表缺少分页条目"));
        }
        if let Some(stable) = candidates(entries, pointer, &mut preview)? {
            return Ok(Release::Stable(stable));
        }
        // 预发布和空列表都需要确认没有剩余页；后续失败仍按失败处理。
        if !next {
            return Ok(preview.map_or(Release::Unavailable, Release::Preview));
        }
        page += 1;
    }
}

fn read_page(mut response: Response<Body>) -> io::Result<(Vec<Value>, bool)> {
    // 206、重定向和无正文的响应都不是完整发布列表。
    let status = response.status();
    if status != StatusCode::OK || response.headers().contains_key(header::CONTENT_RANGE) {
        return Err(io::Error::other(format!("GitHub 未返回完整发布列表 (HTTP {})", status.as_u16())));
    }
    let next = next_page(response.headers())?;
    let entries = serde_json::from_slice(&http::read_body(response.body_mut(), PAGE_LIMIT)?)?;
    Ok((entries, next))
}

fn next_page(headers: &HeaderMap) -> io::Result<bool> {
    // 任何坏的分页头都不能当作最后一页；GitHub 未分页时省略 Link。
    let mut next = false;
    for value in headers.get_all(header::LINK).iter() {
        for link in value.to_str().map_err(io::Error::other)?.split(',') {
            next |= next_relation(link)?;
        }
    }
    Ok(next)
}

fn next_relation(link: &str) -> io::Result<bool> {
    // GitHub 的分页目标可能使用 repositories/{id}，只检查分页关系。
    let params = link.trim().strip_prefix('<').and_then(|value| value.split_once('>')).map(|(_, params)| params.trim_start());
    match params.and_then(|params| params.strip_prefix(';')).map(str::trim) {
        Some("rel=\"next\"") => Ok(true),
        Some("rel=\"prev\"" | "rel=\"first\"" | "rel=\"last\"") => Ok(false),
        _ => Err(io::Error::other("GitHub 发布列表分页头无效")),
    }
}

fn candidates(entries: Vec<Value>, pointer: &str, preview: &mut Option<String>) -> io::Result<Option<String>> {
    for mut entry in entries {
        // 草稿可能只对持令牌的维护者可见，不能披露标签或抢占正式版。
        if flag(&entry, "draft")? {
            continue;
        }
        let prerelease = flag(&entry, "prerelease")?;
        let tag = tag(&mut entry, pointer)?;
        if !prerelease {
            return Ok(Some(mem::take(tag)));
        }
        if preview.is_none() {
            *preview = Some(mem::take(tag));
        }
    }
    Ok(None)
}

fn flag(release: &Value, key: &str) -> io::Result<bool> {
    // 缺少位标志不会默认为 false，避免把格式错误的条目误报成正式发布。
    release[key].as_bool().ok_or_else(|| io::Error::other(format!("GitHub 发布记录缺少布尔字段 {key}")))
}

fn tag<'a>(release: &'a mut Value, pointer: &str) -> io::Result<&'a mut String> {
    // 使用和 latest 相同的指针，不从网页、附件或本地版本补一个标签。
    match release.pointer_mut(pointer) {
        Some(Value::String(tag)) if !tag.trim().is_empty() => Ok(tag),
        _ => Err(io::Error::other(format!("GitHub 发布记录缺少标签字段 {pointer}"))),
    }
}
