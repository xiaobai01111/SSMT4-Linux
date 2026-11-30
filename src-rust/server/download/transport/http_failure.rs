//! 保留 HTTP 状态和服务器给出的最早重试间隔。原始头部和网址不进入错误输出。

use super::{TransferError, response};
use std::{
    fmt,
    time::{Duration, SystemTime},
};
use ureq::http::{HeaderMap, header};

/// 错误详情不保留源 URL 和服务端原始头文本。
#[derive(Clone, Copy, Debug)]
pub(in super::super) struct HttpFailure {
    pub(in super::super) status: u16,
    pub(in super::super) retry_after: Option<Duration>,
}

impl HttpFailure {
    /// 非法头只影响对退避的提示，原始 HTTP 状态仍用于错误分类。
    pub(super) fn from_headers(status: u16, headers: &HeaderMap) -> TransferError {
        let retry_after = response::unique(headers, header::RETRY_AFTER).ok().flatten();
        let retry_after = retry_after.and_then(after);
        TransferError::Http(Self { status, retry_after })
    }

    /// 只重试明确可恢复的 HTTP 状态，常见永久错误直接结束该源。
    pub(super) fn temporary(self) -> bool {
        crate::server::http::temporary_status(self.status)
    }

    /// 只有流量控制和暂时服务不可用有来源级 Retry-After 约束。
    pub(super) fn source_delay(self) -> Option<Duration> {
        if matches!(self.status, 429 | 503) { self.retry_after } else { None }
    }
}

/// Retry-After 用非负秒数，或用带 GMT 的 HTTP 日期表达最早再次尝试时刻。
fn after(value: &str) -> Option<Duration> {
    if !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()) {
        let seconds = value.parse::<u64>();
        return Some(seconds.map_or(Duration::MAX, Duration::from_secs));
    }
    // HTTP 日期从当前墙钟换算为间隔。之后的等待以单调时钟实现。
    let date = httpdate::parse_http_date(value);
    let parsed_date = date.ok()?;
    Some(parsed_date.duration_since(SystemTime::now()).unwrap_or_default())
}

impl fmt::Display for HttpFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.retry_after {
            Some(wait) => write!(f, "HTTP 状态 {}（服务建议等待 {wait:?}）", self.status),
            None => write!(f, "HTTP 状态 {}", self.status),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_all_http_date_forms_and_ignores_invalid_dates() {
        for value in ["Sun, 06 Nov 1994 08:49:37 GMT", "Sunday, 06-Nov-94 08:49:37 GMT", "Sun Nov  6 08:49:37 1994"] {
            assert_eq!(after(value), Some(Duration::ZERO));
        }
        assert_eq!(after("invalid date"), None);
    }
}
