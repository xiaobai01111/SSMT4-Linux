//! 各助手进程按当前 GitHub 凭据共享冷却期限，独立镜像不经过此判定。

use rusqlite::{Connection, OptionalExtension, params};
use sha2::{Digest, Sha256};
use std::{io, time::UNIX_EPOCH};
use time::OffsetDateTime;
use ureq::{
    Body,
    http::{HeaderMap, HeaderValue, Response},
};

#[derive(Debug, thiserror::Error)]
#[error("GitHub API 限流（HTTP {status}），请在 {until} 后重试")]
pub(in crate::server) struct RateLimit {
    status: u16,
    until: OffsetDateTime,
}

// 只将请求身份的摘要作为缓存键，保存、清除或替换令牌后立即使用对应的配额。
pub(super) fn key(auth: Option<&HeaderValue>) -> String {
    let Some(value) = auth else {
        return "github-limit:anonymous".into();
    };
    let hash: String = Sha256::digest(value.as_bytes()).iter().map(|b| format!("{b:02x}")).collect();
    format!("github-limit:{hash}")
}

impl RateLimit {
    fn error(status: u16, end: i64) -> io::Error {
        let until = OffsetDateTime::from_unix_timestamp(end).unwrap_or(OffsetDateTime::UNIX_EPOCH);
        io::Error::other(Self { status, until })
    }
}

pub(super) fn check(db: &Connection, key: &str) -> io::Result<()> {
    // SQLite 的时间在每次请求前求值，
    // 重新打开页面或启动另一助手都不会提前解禁。
    let limited = db
        .query_row("SELECT CAST(value AS INTEGER), expires_at FROM cache WHERE key=?1 AND expires_at>unixepoch()", [key], |r| {
            let status = r.get(0)?;
            let end = r.get(1)?;
            Ok(RateLimit::error(status, end))
        })
        .optional()
        .map_err(io::Error::other)?;
    limited.map_or(Ok(()), Err)
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(name)?;
    value.to_str().ok()
}

fn retry_time(raw: &str, now: i64) -> Option<i64> {
    // Retry-After 可为相对秒数或 HTTP 日期，
    // 两种格式都换成绝对 UTC 秒数保存。
    if let Ok(delay) = raw.parse::<u32>() {
        return now.checked_add(i64::from(delay));
    }
    let date = httpdate::parse_http_date(raw).ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(date.as_secs()).ok()
}

fn message_limited(body: &mut Body) -> bool {
    // 某些次级限流只有 JSON 错误消息，
    // 普通权限拒绝仍保留原来的 HTTP 403。
    let message = super::read_body(body, 8192).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok());
    let text = message.as_ref().and_then(|json| json["message"].as_str()).unwrap_or("").to_ascii_lowercase();
    text.contains("rate limit") || text.contains("abuse detection")
}

fn deadline(response: &mut Response<Body>, now: i64) -> Option<i64> {
    let status = response.status().as_u16();
    if !matches!(status, 403 | 429) {
        return None;
    }
    let headers = response.headers();
    let empty = header(headers, "x-ratelimit-remaining") == Some("0");
    let reset = header(headers, "x-ratelimit-reset").and_then(|s| s.parse::<i64>().ok()).filter(|_| empty);
    let after = header(headers, "retry-after").and_then(|s| retry_time(s, now));
    // 有剩余额度的普通 403 也可带例行 reset 头，不能据此封锁其它仓库。
    // 两个期限并存时等待更晚的那个，超出可展示日期范围的值交给默认退避。
    let timed = after.into_iter().chain(reset).filter(|at| OffsetDateTime::from_unix_timestamp(*at).is_ok()).max();
    if let Some(end) = timed {
        return Some(end.max(now));
    }
    (empty || status == 429 || message_limited(response.body_mut())).then_some(now + 60)
}

pub(super) fn observe(db: &Connection, key: &str, response: &mut Response<Body>) -> io::Result<()> {
    let status = response.status().as_u16();
    let now = OffsetDateTime::now_utc().unix_timestamp();
    let Some(end) = deadline(response, now) else {
        return Ok(());
    };
    // 并发响应以较晚的恢复时间为准，避免慢到的旧响应缩短已经登记的等候期。
    let saved = db.execute(
        "INSERT INTO cache(key,value,expires_at) VALUES (?1,?2,?3) ON CONFLICT(key) DO UPDATE
         SET value=excluded.value, expires_at=excluded.expires_at WHERE excluded.expires_at>cache.expires_at",
        params![key, status.to_string(), end],
    );
    saved.map_err(io::Error::other)?;
    Err(RateLimit::error(status, end))
}

#[cfg(test)]
mod tests;
