//! 只保存提交号或发布标签。每次检测仍询问上游，304 时才采用已保存的字段。

use super::{authorize, rate_limit};
use crate::server::database::{self, CacheEntry};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io;
use ureq::{
    Agent, Body, Error,
    http::{Request, Response, header},
};

// 表明请求已使用与缓存键相同的凭据快照，避免请求发出前替换令牌造成身份错配。
#[derive(Clone)]
pub(super) struct Authorized;

#[derive(Serialize, Deserialize)]
struct Field {
    etag: String,
    value: String,
}

pub(in crate::server) fn field(agent: &Agent, url: &str, pointer: &str) -> Result<String, Error> {
    let mut request = Request::get(url).body(())?;
    authorize(&mut request, crate::server::config::github_token::load)?;
    request.extensions_mut().insert(Authorized);
    // 可见字段由 URL、指针和认证身份共同确定；地址中的查询参数也只以摘要落盘。
    let identity = rate_limit::key(request.headers().get(header::AUTHORIZATION));
    let hash = Sha256::digest(format!("{url}\0{pointer}\0{identity}").as_bytes());
    let key: String = hash.iter().map(|b| format!("{b:02x}")).collect();
    let db = database::for_user()?;
    let cache_key = format!("metadata-field:{key}");
    validate(&db.entry(&cache_key)?, pointer, |etag| {
        if let Some(value) = etag {
            request.headers_mut().insert(header::IF_NONE_MATCH, value);
        }
        agent.run(request)
    })
}

fn validate(
    entry: &CacheEntry,
    pointer: &str,
    fetch: impl FnOnce(Option<header::HeaderValue>) -> Result<Response<Body>, Error>,
) -> Result<String, Error> {
    // 弱 ETag 也可用于 If-None-Match，保持服务端给出的引号与 W/ 前缀。
    let saved: Option<Field> = entry.load()?;
    let tag = saved.as_ref().and_then(|f| header::HeaderValue::from_str(&f.etag).ok());
    // 损坏的缓存标签无法放入请求头，服务器此时必须提供完整响应。
    let conditional = tag.is_some();
    let mut response = fetch(tag)?;
    // 服务端确认同一表示才复用，404、权限变更与其他失败直接回传。
    if response.status().as_u16() == 304 {
        return saved.filter(|_| conditional).map(|f| f.value).ok_or_else(|| io::Error::other("收到 304，但没有可用的元数据缓存").into());
    }
    let value = read_value(response.body_mut(), pointer)?;
    if let Some(etag) = cacheable_tag(&response) {
        let field = Field { etag: etag.to_owned(), value };
        entry.save(&field)?;
        return Ok(field.value);
    }
    Ok(value)
}

// 只复制约定的字符串字段，页面用不到的发布正文和用户信息不会进入缓存。
fn read_value(body: &mut Body, pointer: &str) -> io::Result<String> {
    // 提交信息和发布元数据沿用一 MiB 的正文预算。
    let bytes = super::read_body(body, 1024 * 1024)?;
    let metadata: serde_json::Value = serde_json::from_slice(&bytes)?;
    let value =
        metadata.pointer(pointer).and_then(|v| v.as_str()).ok_or_else(|| io::Error::other(format!("上游响应缺少字段 {pointer}")))?;
    Ok(value.to_owned())
}

// 私有响应只在当前凭据的本地缓存复用；声明 no-store 的响应不落盘。
fn cacheable_tag(response: &Response<Body>) -> Option<&str> {
    let headers = response.headers();
    let directives = headers.get_all(header::CACHE_CONTROL).iter().filter_map(|v| v.to_str().ok());
    if directives.flat_map(|v| v.split(',')).any(|d| d.trim().eq_ignore_ascii_case("no-store")) {
        return None;
    }
    // 未返回校验标签的镜像照常返回字段，下次重新下载。
    let tag = headers.get(header::ETAG)?;
    tag.to_str().ok()
}

#[test]
fn a_release_is_revalidated_and_permission_errors_stay_visible() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = database::Database::open_at(&dir.path().join("state.db"))?;
    let entry = db.entry("test-release")?;
    let first = validate(&entry, "/tag", |etag| {
        assert!(etag.is_none());
        let body = Body::builder().data(br#"{"tag":"v1"}"#.to_vec());
        Ok(Response::builder().status(200).header(header::ETAG, "W/\"1\"").body(body)?)
    })?;
    // 304 没有正文；仅当实际发送的校验标签属于同一条记录才使用 v1。
    let same = validate(&entry, "/tag", |etag| {
        assert_eq!(etag.unwrap(), "W/\"1\"");
        Ok(Response::builder().status(304).body(Body::builder().data(Vec::new()))?)
    })?;
    assert_eq!(same, first);
    assert_eq!(same, "v1");
    // 不同来源不能接受这条记录的 304；已有缓存也不能掩盖新的权限错误。
    let unexpected =
        validate(&db.entry("other-release")?, "/tag", |_| Ok(Response::builder().status(304).body(Body::builder().data(Vec::new()))?));
    assert!(unexpected.is_err());
    let denied = validate(&entry, "/tag", |_| Err(Error::StatusCode(403)));
    assert!(matches!(denied, Err(Error::StatusCode(403))));
    Ok(())
}
