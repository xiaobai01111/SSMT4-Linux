//! 用范围探测确认是否可定位，再从同一表示读取并验证单个完整区间。

use super::{
    Client, Representation, Run, Stop, TransferError,
    client::RangeRequest,
    http_failure::HttpFailure,
    received::{InFlight, Reading, ReceivedBlock},
    representation::strong_etag,
    response::{self, Stream},
    span::{self, ContentRange, Span},
};
use std::io::ErrorKind;
use ureq::{
    Body,
    http::{HeaderMap, Response, StatusCode, header},
};
use url::Url;

/// 探测可提供可复用的完整响应、证明可定位，或要求再发无条件 GET。
pub(super) enum Probe {
    Whole(Representation, Stream),
    Ranged(Representation),
    Sequential,
}

/// 实际请求第一个字节。Accept-Ranges 声明无法代替接收正文。
pub(super) fn probe(client: &Client, url: Url, run: &Run<'_>) -> Result<Probe, TransferError> {
    let range = RangeRequest { span: Span::PROBE, etag: None, follow_redirects: true };
    let (effective, response) = client.open_url(url, Some(range), run.stop)?;
    match response.status() {
        StatusCode::OK => {
            let (identity, stream) = whole(effective, response, run)?;
            Ok(Probe::Whole(identity, stream))
        }
        StatusCode::PARTIAL_CONTENT => partial_probe(effective, response, run),
        StatusCode::RANGE_NOT_SATISFIABLE => empty_probe(response.headers(), run),
        status => Err(HttpFailure::from_headers(status.as_u16(), response.headers())),
    }
}

/// 固定成员不允许使用服务器返回的整包，也不依赖 ETag 拼接多次响应。
pub(super) fn member(url: Url, (span, total): (Span, u64), run: &Run<'_>) -> Result<(Representation, Stream), TransferError> {
    let request = RangeRequest { span, etag: None, follow_redirects: true };
    let (final_url, response) = run.client.open_url(url, Some(request), run.stop)?;
    match response.status() {
        StatusCode::PARTIAL_CONTENT => {}
        StatusCode::OK => return Err(TransferError::Protocol("来源忽略了请求的固定区间")),
        status => return Err(HttpFailure::from_headers(status.as_u16(), response.headers())),
    }
    if validate_headers(response.headers(), span)?.total != Some(total) {
        return Err(span::invalid());
    }
    // 本地暂存从成员的第零字节开始，用顺序 EOF 回执而不是分块账本。
    let length = Some(span.len());
    let identity =
        Representation { final_url, source_index: run.source_index, length, strong_etag: None, ranges: false, chunk_size: run.chunk_size };
    Ok((identity, Stream::from_body(response.into_body(), length)))
}

/// 返回响应头验证过的完整流，尚未开始交付实体。
pub(super) fn whole(url: Url, response: Response<Body>, run: &Run<'_>) -> Result<(Representation, Stream), TransferError> {
    // 非 200 的错误响应不允许用带歧义的表示头掩盖状态错误。
    if response.status() != StatusCode::OK {
        return Err(HttpFailure::from_headers(response.status().as_u16(), response.headers()));
    }
    let identity = Representation::from_headers(url, response.headers(), run)?;
    let stream = Stream::new(response)?;
    Ok((identity, stream))
}

fn empty_probe(headers: &HeaderMap, run: &Run<'_>) -> Result<Probe, TransferError> {
    // bytes */0 只是探测结果，需要 GET 成功的顺序空响应证实。
    let content = ContentRange::from_headers(headers)?;
    if content.span.is_none() && content.total == Some(0) {
        run.check_length(content.total)?;
        return Ok(Probe::Sequential);
    }
    Err(HttpFailure::from_headers(416, headers))
}

/// 必须通过长度精确为 1 的读取，服务器给出的 206 才证明支持单范围。
fn partial_probe(url: Url, response: Response<Body>, run: &Run<'_>) -> Result<Probe, TransferError> {
    let mut metadata = Representation::from_headers(url, response.headers(), run)?;
    let content = validate_headers(response.headers(), Span::PROBE)?;
    let body = Stream::from_body(response.into_body(), metadata.length);
    take_exact(body, Span::PROBE, &run.reading(run.stop, None))?;
    // 探测的 Content-Length 是这一字节的长度，真正总长来自 Content-Range。
    metadata.length = content.total;
    run.check_length(metadata.length)?;
    // 没有可验证的总长或强 ETag 时，后续多个响应不能安全拼成一个文件。
    let unidentified = metadata.strong_etag.is_none() && run.manifest.is_none();
    if unidentified || metadata.length.is_none() {
        return Ok(Probe::Sequential);
    }
    metadata.ranges = true;
    Ok(Probe::Ranged(metadata))
}

/// 工人只负责网络和块缓冲，不直接修改暂存或任务状态。
pub(super) struct Part<'a> {
    pub(super) run: &'a Run<'a>,
    pub(super) representation: &'a Representation,
}

impl<'a> Part<'a> {
    pub(super) fn read_block(&self, span: Span, stop: &Stop<'_>) -> Result<ReceivedBlock<'a>, TransferError> {
        let body = self.open_part(span, stop)?;
        let ticket = InFlight::new(self.run.observer);
        let bytes = take_exact(body, span, &self.run.reading(stop, Some(&ticket)))?;
        if let Some(manifest) = self.run.manifest {
            manifest.verify(span, &bytes)?;
        }
        Ok(ReceivedBlock { bytes, ticket })
    }

    /// 绑定最终资源。镜像变化时不能转发旧 If-Range，也不能向新位置匿名重取。
    fn open_part(&self, span: Span, stop: &Stop<'_>) -> Result<Stream, TransferError> {
        let request = RangeRequest { span, etag: self.representation.strong_etag.as_deref(), follow_redirects: false };
        let (_, response) = self.run.client.open_url(self.representation.final_url.clone(), Some(request), stop)?;
        validate_part_status(&response)?;
        self.checked_body(response, span)
    }

    /// 只有响应头与请求的半开区间、资源身份都一致，才构造可读正文。
    fn checked_body(&self, response: Response<Body>, span: Span) -> Result<Stream, TransferError> {
        let headers = response.headers();
        let content = validate_headers(headers, span)?;
        self.verify_representation(content.total, strong_etag(headers)?)?;
        Ok(Stream::from_body(response.into_body(), Some(span.len())))
    }

    /// 总长是协议边界；ETag 不匹配会撤回对该表示的写权。
    fn verify_representation(&self, total: Option<u64>, etag: Option<&str>) -> Result<(), TransferError> {
        if total != self.representation.length {
            return Err(span::invalid());
        }
        if self.run.manifest.is_none() && etag != self.representation.strong_etag.as_deref() {
            return Err(TransferError::RestartStream);
        }
        Ok(())
    }
}

/// 200、416 和新 Location 意味旧工人不能继续交付。
fn validate_part_status(response: &Response<Body>) -> Result<(), TransferError> {
    match response.status() {
        StatusCode::PARTIAL_CONTENT => Ok(()),
        StatusCode::OK => Err(TransferError::RestartStream),
        StatusCode::RANGE_NOT_SATISFIABLE => unavailable_range(response.headers()),
        status if status.is_redirection() => Err(TransferError::RestartStream),
        status => Err(HttpFailure::from_headers(status.as_u16(), response.headers())),
    }
}

fn unavailable_range(headers: &HeaderMap) -> Result<(), TransferError> {
    let content = ContentRange::from_headers(headers)?;
    if content.span.is_some() {
        return Err(span::invalid());
    }
    // 旧区间已失效，调用者须排空所有旧工人后隔离暂存。
    Err(TransferError::RestartStream)
}

/// 无 Content-Length 时用正文结束验证长度；存在时必须与请求精确一致。
fn validate_headers(headers: &HeaderMap, expected: Span) -> Result<ContentRange, TransferError> {
    response::identity(headers)?;
    let content = ContentRange::from_headers(headers)?;
    let length = response::length(headers)?;
    if content.span != Some(expected) || length.is_some_and(|size| size != expected.len()) {
        return Err(span::invalid());
    }
    if is_multipart(headers)? {
        return Err(TransferError::Protocol("不接受多区间正文"));
    }
    Ok(content)
}

/// 单区间请求不接纳 multipart/byteranges。
fn is_multipart(headers: &HeaderMap) -> Result<bool, TransferError> {
    let mime = response::unique(headers, header::CONTENT_TYPE)?;
    Ok(mime.is_some_and(|value| {
        let media = value.split(';').next().unwrap_or_default();
        media.trim().eq_ignore_ascii_case("multipart/byteranges")
    }))
}

fn take_exact(mut stream: Stream, span: Span, reading: &Reading<'_>) -> Result<Vec<u8>, TransferError> {
    // 单块已由调度器限制到内存预算，完整读完前不把私有缓冲交给写入端。
    let mut buffer = vec![0; span.len() as usize];
    consume_block(&mut stream, &mut buffer, reading)?;
    // 多读一次验证 HTTP 终止边界，也能发现实体长于声明区间。
    if stream.next_bytes(&mut [0], reading)? != 0 {
        return Err(TransferError::Protocol("区间响应正文过长"));
    }
    Ok(buffer)
}

/// 中途断开要丢弃整个私有块，调用方从未见到这段未完成的数据。
pub(super) fn consume_block(stream: &mut Stream, mut buffer: &mut [u8], reading: &Reading<'_>) -> Result<(), TransferError> {
    while !buffer.is_empty() {
        let count = stream.next_bytes(buffer, reading)?;
        if count == 0 {
            return Err(TransferError::read_failure(ErrorKind::UnexpectedEof));
        }
        buffer = &mut buffer[count..];
    }
    Ok(())
}
