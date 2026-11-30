//! 可信清单提供跨请求、跨镜像的内容证明。块通过摘要核对后才交给暂存。

use super::super::ChunkManifest;
use super::{BUFFER_BYTES, MAX_BLOCK_BYTES, Run, Sink, TransferError, range::consume_block, response::Stream, span::Span};
use sha2::{Digest, Sha256};

/// 从规格借用哈希表，工人不会复制整份摘要清单。
#[derive(Clone, Copy)]
pub(super) struct Manifest<'a>(&'a ChunkManifest);

impl<'a> Manifest<'a> {
    /// 固定布局也限制分段工人和顺序校验所需的单份私有缓冲。
    pub(super) fn checked(list: &'a ChunkManifest) -> Result<Self, TransferError> {
        let width = list.chunk_size as usize;
        if width == 0 || list.length.div_ceil(width as u64) != list.hashes.len() as u64 {
            return Err(TransferError::Protocol("可信清单布局无效"));
        }
        Ok(Self(list))
    }

    pub(super) fn length(self) -> u64 {
        self.0.length
    }

    pub(super) fn width(self) -> usize {
        self.0.chunk_size as usize
    }

    /// 超宽块不能用于并行/跨源区间复用，顺序路径用固定缓冲增量核对。
    pub(super) fn fits_in_memory(self) -> bool {
        self.width() <= MAX_BLOCK_BYTES
    }

    /// 源的可靠长度若存在，必须与调用方清单吻合。
    pub(super) fn check_length(self, length: Option<u64>) -> Result<(), TransferError> {
        if length.is_some_and(|length| length != self.length()) {
            return Err(TransferError::Protocol("来源长度与可信清单不符"));
        }
        Ok(())
    }

    /// 源不因提供相同 ETag 或相同长度就取得对可信区间的写入权。
    pub(super) fn verify(self, span: Span, bytes: &[u8]) -> Result<(), TransferError> {
        self.verify_digest(span.start, Sha256::digest(bytes).into())
    }

    /// 两种块接收方式最终按相同索引核对同一清单。
    fn verify_digest(self, start: u64, actual: [u8; 32]) -> Result<(), TransferError> {
        let index = (start / self.width() as u64) as usize;
        let expected = self.0.hashes.get(index);
        let expected = expected.ok_or(TransferError::Protocol("分块索引超出可信清单"))?;
        if actual != *expected {
            return Err(TransferError::Protocol("正文分块与可信 SHA-256 不符"));
        }
        Ok(())
    }

    /// 无 Range 时仍按可信块验证，逐块交付并核对最终流结束边界。
    pub(super) fn copy(self, stream: &mut Stream, output: (&Run<'_>, &mut dyn Sink)) -> Result<u64, TransferError> {
        let (run, sink) = output;
        let mut start = 0;
        let mut buffer = vec![0; if self.fits_in_memory() { self.width() } else { 0 }];
        while start < self.length() {
            let span = Span::at(start, self.width() as u64, self.length());
            self.copy_block(span, stream, (run, sink, &mut buffer))?;
            start = span.end;
        }
        // 必须等 HTTP 帧结束，成功核对所有摘要也不能接受后面尚有额外数据。
        if stream.next_bytes(&mut [0], &run.reading(run.stop, None))? != 0 {
            return Err(TransferError::Protocol("正文超出可信清单长度"));
        }
        Ok(start)
    }

    /// 常规块先完整校验再交给暂存，避免写入错误镜像的块。
    fn copy_block(self, span: Span, stream: &mut Stream, output: (&Run<'_>, &mut dyn Sink, &mut [u8])) -> Result<(), TransferError> {
        let (run, sink, buffer) = output;
        if !self.fits_in_memory() {
            return self.copy_large_block(span, stream, (run, sink));
        }
        let bytes = &mut buffer[..span.len() as usize];
        consume_block(stream, bytes, &run.reading(run.stop, None))?;
        self.verify(span, bytes)?;
        sink.write_at(span.start, bytes).map_err(TransferError::Write)
    }

    /// 超宽块写入本任务的顺序私有暂存，此时块还未核准，也不能跨源续传。
    fn copy_large_block(self, span: Span, stream: &mut Stream, output: (&Run<'_>, &mut dyn Sink)) -> Result<(), TransferError> {
        let (run, sink) = output;
        let mut offset = span.start;
        let mut hash = Sha256::new();
        let mut buffer = [0; BUFFER_BYTES];
        while offset < span.end {
            let size = (span.end - offset).min(BUFFER_BYTES as u64) as usize;
            let bytes = &mut buffer[..size];
            consume_block(stream, bytes, &run.reading(run.stop, None))?;
            hash.update(&*bytes);
            sink.write_at(offset, bytes).map_err(TransferError::Write)?;
            offset += size as u64;
        }
        self.verify_digest(span.start, hash.finalize().into())
    }
}
