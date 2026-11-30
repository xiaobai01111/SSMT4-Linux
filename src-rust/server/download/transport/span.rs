//! 解析服务器的闭区间，内部统一使用半开区间，避免尾块和极大偏移的溢出。

use super::{TransferError, response};
use ureq::http::{HeaderMap, header};

/// 同一跨度从请求构造到数据交付均使用相同半开边界。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Span {
    pub(super) start: u64,
    pub(super) end: u64,
}

impl Span {
    pub(super) const PROBE: Self = Self { start: 0, end: 1 };

    /// 已验证 start < end，发送 HTTP 时末字节恢复为闭区间。
    pub(super) fn header(self) -> String {
        format!("bytes={}-{}", self.start, self.end - 1)
    }

    /// 端点已按长度和下界裁剪或校验。
    pub(super) fn len(self) -> u64 {
        self.end - self.start
    }

    /// 按当前总长裁剪最后一块，饱和加法避免极大文件偏移环绕。
    pub(super) fn at(start: u64, size: u64, total: u64) -> Self {
        Self { start, end: total.min(start.saturating_add(size)) }
    }
}

/// 416 的 */N 没有跨度，206 的起止在某些服务器上可能缺总长。
pub(super) struct ContentRange {
    pub(super) span: Option<Span>,
    pub(super) total: Option<u64>,
}

impl ContentRange {
    /// 重复响应头、中间额外空白和非字节单位都不进入表示计算。
    pub(super) fn from_headers(headers: &HeaderMap) -> Result<Self, TransferError> {
        let value = response::unique(headers, header::CONTENT_RANGE)?.ok_or_else(invalid)?;
        let range = value.strip_prefix("bytes ").ok_or_else(invalid)?;
        let (bounds, size) = range.split_once('/').ok_or_else(invalid)?;
        let total = if size == "*" { None } else { Some(decimal(size)?) };
        if bounds == "*" && total.is_some() {
            return Ok(Self { span: None, total });
        }
        let span = bounded_span(bounds, total)?;
        Ok(Self { span: Some(span), total })
    }
}

/// 区间的尾字节不能等于 u64::MAX，否则无法表示其半开终点。
fn bounded_span(bounds: &str, total: Option<u64>) -> Result<Span, TransferError> {
    let (first, last) = bounds.split_once('-').ok_or_else(invalid)?;
    let start = decimal(first)?;
    let end = decimal(last)?.checked_add(1).ok_or_else(invalid)?;
    if start >= end || total.is_some_and(|total| end > total) {
        return Err(invalid());
    }
    Ok(Span { start, end })
}

/// 长度和偏移均使用无符号十进制，不能接受正号或其他符号。
fn decimal(raw: &str) -> Result<u64, TransferError> {
    if raw.is_empty() || !raw.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let parsed = raw.parse();
    parsed.map_err(|_| invalid())
}

pub(super) fn invalid() -> TransferError {
    TransferError::Protocol("Content-Range 无效或与请求区间不符")
}
