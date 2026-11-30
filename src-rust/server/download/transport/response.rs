//! 按下载协议检验表示头，再读取由 HTTP 库定界的字节流。

use super::{BUFFER_BYTES, TransferError, check_stop, deadline, http_failure::HttpFailure, received::Reading};
use std::io::{BufRead, BufReader};
use ureq::{
    Body, BodyReader,
    http::{HeaderMap, HeaderName, Response, StatusCode, header},
};

/// 检查只应有一个值的头，拒绝在重复或非文本值中任意选取。
pub(super) fn unique(headers: &HeaderMap, key: HeaderName) -> Result<Option<&str>, TransferError> {
    let values = headers.get_all(key);
    let mut values = values.iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(TransferError::Protocol("重复的响应头"));
    }
    value.to_str().map(Some).map_err(|_| TransferError::Protocol("响应头含无效字符"))
}

/// 仅接受无需额外解码的 Content-Length，或 HTTP 定界层支持的 chunked。
pub(super) fn length(headers: &HeaderMap) -> Result<Option<u64>, TransferError> {
    let length = unique(headers, header::CONTENT_LENGTH)?;
    let encoding = unique(headers, header::TRANSFER_ENCODING)?;
    if encoding.is_some_and(|value| length.is_some() || !value.eq_ignore_ascii_case("chunked")) {
        return Err(TransferError::Protocol("正文传输编码或长度冲突"));
    }
    length.map(parse_length).transpose()
}

/// 声明长度只含十进制数字，不接受符号和分隔列表。
fn parse_length(value: &str) -> Result<u64, TransferError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(TransferError::Protocol("Content-Length 无效"));
    }
    let parsed = value.parse();
    parsed.map_err(|_| TransferError::Protocol("正文长度溢出"))
}

pub(super) fn identity(headers: &HeaderMap) -> Result<(), TransferError> {
    // 不接受强制压缩。区间和本地文件偏移必须基于完全相同的实体字节。
    if unique(headers, header::CONTENT_ENCODING)?.is_some_and(|value| !value.eq_ignore_ascii_case("identity")) {
        return Err(TransferError::Protocol("Content-Encoding 非 identity"));
    }
    Ok(())
}

/// 正文流保留已验证的长度提示，调用方还须检查实际偏移。
pub(super) struct Stream {
    pub(super) length: Option<u64>,
    reader: BufReader<BodyReader<'static>>,
}

impl Stream {
    /// 只有完整成功响应允许进入顺序读取路径。
    pub(super) fn new(response: Response<Body>) -> Result<Self, TransferError> {
        if response.status() != StatusCode::OK {
            return Err(HttpFailure::from_headers(response.status().as_u16(), response.headers()));
        }
        // 先检验消息定界与表示类型，避免写入成功前才发现协议冲突。
        let headers = response.headers();
        identity(headers)?;
        if headers.contains_key(header::CONTENT_RANGE) {
            return Err(TransferError::Protocol("顺序响应含 Content-Range"));
        }
        let length = length(headers)?;
        Ok(Self::from_body(response.into_body(), length))
    }

    /// 供已独立验证 206 状态和区间边界的读取路径使用。
    pub(super) fn from_body(body: Body, length: Option<u64>) -> Self {
        Self { length, reader: BufReader::with_capacity(BUFFER_BYTES, body.into_reader()) }
    }

    pub(super) fn next_bytes(&mut self, output: &mut [u8], reading: &Reading<'_>) -> Result<usize, TransferError> {
        check_stop(reading.stop)?;
        // 每条连接只预读一个有界缓冲，留存尚未发放的正文直到其获得额度。
        let fresh = self.reader.buffer().is_empty();
        let result = deadline::during(reading.timeout, reading.stop, || self.reader.fill_buf());
        if let Ok(bytes) = result.as_ref()
            && fresh
        {
            reading.record(bytes.len());
        }
        check_stop(reading.stop)?;
        let input = result.map_err(TransferError::body)?;
        // 本地限速等待在网络时限之外，预读后的字节也可以被停止命令丢弃。
        let amount = reading.permit(input.len().min(output.len()))?;
        output[..amount].copy_from_slice(&input[..amount]);
        self.reader.consume(amount);
        Ok(amount)
    }
}
