//! 复用已写入并完整验证的部分。首个缺块响应也是表示确认，避免额外探测。

use super::{
    RangeResume, Representation, Run, Sink, TransferError, Unit, check_stop, client, range::Part, received::ReceivedBlock, representation,
    resume::Blocks, span::Span, workers,
};

/// 重建的记录可能有空洞，只把已校验且写过的整块交给游标跳过。
pub(super) fn transfer(resumed: RangeResume, run: &Run<'_>, sink: &mut dyn Sink) -> Result<u64, TransferError> {
    let RangeResume { representation, confirmed } = resumed;
    let mut blocks = layout(&representation, run)?;
    blocks.restored(confirmed)?;
    check_stop(run.stop)?;
    // 除已确认覆盖全文件的情况外，建立暂存和写入之前先验证首个缺块。
    let part = Part { run, representation: &representation };
    let first = first_block(&blocks, &part, run)?;
    sink.begin(&representation).map_err(TransferError::Write)?;
    if let Some((span, bytes)) = first {
        sink.write_at(span.start, &bytes.release()).map_err(TransferError::Write)?;
        // 首个缺块与并行收件使用相同的确认顺序。
        run.retry.confirm(run.key(Unit::Block(span.start)))?;
        blocks.mark_initial(span);
    }
    workers::ranged((&representation, blocks), run, sink)
}

/// 继续时块宽和表示条件必须都匹配，弱标签不会发送给服务器。
fn layout(representation: &Representation, run: &Run<'_>) -> Result<Blocks, TransferError> {
    run.check_length(representation.length)?;
    let chunk_size = run.chunk_size;
    // 传给连接器的持久最终 URL 必须满足正常来源的 URL 约束。
    let url = client::parse_source(representation.final_url.as_str())?;
    let length = representation
        .length
        .filter(|length| supports_resume(representation, run) && *length > 0 && url == representation.final_url)
        .ok_or(TransferError::RestartStream)?;
    Ok(Blocks::new(length, chunk_size as u64))
}

/// 有可信清单可复用无标签的已校验数据，否则只能靠强表示标签。
fn supports_resume(representation: &Representation, run: &Run<'_>) -> bool {
    let chunk_size = run.chunk_size;
    let usable = representation.ranges && representation.chunk_size == chunk_size && chunk_size <= super::MAX_BLOCK_BYTES;
    let tagged = run.manifest.is_some() || representation.strong_etag.as_deref().is_some_and(representation::is_strong);
    usable && tagged
}

/// 条件固定在旧表示的最终地址。If-Range 服务器不会额外收到第零字节探测。
fn first_block<'a>(blocks: &Blocks, part: &Part<'a>, run: &Run<'_>) -> Result<Option<(Span, ReceivedBlock<'a>)>, TransferError> {
    blocks
        .claim()
        .map(|span| {
            let key = run.key(Unit::Block(span.start));
            let bytes = run.retry.once(key, run.stop, || part.read_block(span, run.stop))?;
            Ok((span, bytes))
        })
        .transpose()
}
