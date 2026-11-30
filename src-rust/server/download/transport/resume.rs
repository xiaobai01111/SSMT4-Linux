//! 在续传时校验已确认区间的布局，从第一个缺块开始测试表示的连续性。

use super::span::Span;
use super::{Representation, TransferError};
use std::sync::atomic::{AtomicU64, Ordering};

/// 接收方须只提供已验证的整块，可把相邻确认区间合并后交给传输。
pub(in super::super) struct RangeResume {
    pub(in super::super) representation: Representation,
    pub(in super::super) confirmed: Vec<(u64, u64)>,
}

/// 原子游标归同一批并发工人使用。已确认区间在整个批次内保持只读。
pub(super) struct Blocks {
    position: AtomicU64,
    stride: u64,
    pub(super) length: u64,
    confirmed: Vec<(u64, u64)>,
    covered: u64,
}

impl Blocks {
    pub(super) fn new(length: u64, stride: u64) -> Self {
        Self { position: AtomicU64::new(0), stride, length, confirmed: Vec::new(), covered: 0 }
    }

    /// 复核布局以保护后续投递和进度计数，重复或非整块的确认记录不能复用。
    pub(super) fn restored(&mut self, ranges: Vec<(u64, u64)>) -> Result<(), TransferError> {
        let mut previous = 0;
        for (start, end) in ranges.iter().copied() {
            let span = Span { start, end };
            if start < previous || !self.aligned(span) {
                return Err(TransferError::Protocol("续传确认区间无效"));
            }
            self.covered += span.len();
            previous = end;
        }
        self.confirmed = ranges;
        Ok(())
    }

    fn aligned(&self, span: Span) -> bool {
        span.start < span.end
            && span.end <= self.length
            && span.start.is_multiple_of(self.stride)
            && (span.end == self.length || span.end.is_multiple_of(self.stride))
    }

    pub(super) fn claim(&self) -> Option<Span> {
        // 最后一块将指针移至长度，消耗完毕后不会绕回零或重复发出。
        let old = self
            .position
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |position| {
                let begin = self.next_missing(position);
                (begin < self.length).then(|| self.span(begin).end)
            })
            .ok()?;
        Some(self.span(self.next_missing(old)))
    }

    fn span(&self, begin: u64) -> Span {
        Span::at(begin, self.stride, self.length)
    }

    fn next_missing(&self, mut start: u64) -> u64 {
        // 先定位到可能包含当前位置的区间，再跳过连续确认的块。
        let index = self.confirmed.partition_point(|&(_, end)| end <= start);
        for &(confirmed, end) in &self.confirmed[index..] {
            if confirmed > start {
                break;
            }
            start = end;
        }
        start
    }

    pub(super) fn completed(&self) -> u64 {
        self.covered
    }

    /// 已从原表示收到并交付续传的验证块；领取指针已经越过它。
    pub(super) fn mark_initial(&mut self, span: Span) {
        self.covered += span.len();
    }

    /// 已确认尾块的实际短长度已扣除，剩余请求可直接按固定块宽向上取整。
    pub(super) fn missing_blocks(&self) -> u64 {
        (self.length - self.covered).div_ceil(self.stride)
    }
}
