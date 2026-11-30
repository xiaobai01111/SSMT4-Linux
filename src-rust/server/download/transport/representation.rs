//! 在写入前确认最终 URL、协商方式、总长和可用的强版本标签。

use super::{Run, TransferError, response};
use ureq::http::{HeaderMap, header};
use url::Url;

/// 同一暂存代的身份以及会影响分块边界的尺寸。
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in super::super) struct Representation {
    pub(in super::super) final_url: Url,
    pub(in super::super) source_index: usize,
    pub(in super::super) length: Option<u64>,
    pub(in super::super) strong_etag: Option<String>,
    pub(in super::super) ranges: bool,
    pub(in super::super) chunk_size: usize,
}

impl Representation {
    /// 表示头仅作身份记录，只有探测经严格验证后才允许开启分段模式。
    pub(super) fn from_headers(final_url: Url, headers: &HeaderMap, run: &Run<'_>) -> Result<Self, TransferError> {
        Ok(Self {
            final_url,
            source_index: run.source_index,
            length: response::length(headers)?,
            strong_etag: strong_etag(headers)?.map(str::to_owned),
            ranges: false,
            chunk_size: run.chunk_size,
        })
    }
}

/// 缺失、弱 ETag 和格式有误的标签均不足以拼接多个独立响应。
pub(super) fn strong_etag(headers: &HeaderMap) -> Result<Option<&str>, TransferError> {
    let value = response::unique(headers, header::ETAG)?;
    Ok(value.filter(|tag| is_strong(tag)))
}

pub(super) fn is_strong(tag: &str) -> bool {
    let quoted = tag.strip_prefix('"').and_then(|tag| tag.strip_suffix('"'));
    // RFC 强标签的 opaque-tag 不含引号、空格及 ASCII 控制字节。
    quoted.is_some_and(|content| content.bytes().all(valid_tag_byte))
}

fn valid_tag_byte(byte: u8) -> bool {
    byte == b'!' || (b'#'..=b'~').contains(&byte)
}
