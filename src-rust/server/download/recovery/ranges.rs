//! 检查点在同步之后写入，恢复时只接管布局和磁盘摘要都吻合的整块。

use super::super::ChunkManifest;
use super::super::integrity::{hash_bytes, hash_span};
use super::super::storage::identity;
use super::ledger::{self, Row, Slot, commit_block, read_layout, read_rows};
use super::{Generation, TransferJournal};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::ops::Range;
use std::path::Path;

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct RangeLayout {
    pub(in super::super) source_index: i64,
    pub(in super::super) final_url: String,
    pub(in super::super) strong_etag: Option<String>,
    pub(in super::super) length: u64,
    pub(in super::super) chunk_size: u32,
}

// 回执只存定长指纹。切镜像后必须继续出示同一清单；新源的强标签不能证明旧源的字节。
#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Proof {
    Tagged([u8; 32]),
    Manifest([u8; 32]),
}

impl Proof {
    pub(super) fn accepts(self, origin: Self) -> bool {
        // 由强标签切到清单后，旧回执仍须在复查时与清单摘要逐块比对。
        self == origin || matches!((self, origin), (Self::Manifest(_), Self::Tagged(_)))
    }

    pub(super) fn check(self, layout: &RangeLayout, current: Self) -> io::Result<()> {
        let valid = match self {
            // 清单摘要跨源可比；强标签只在它所绑定的布局中有效。
            Self::Manifest(_) => self == current,
            Self::Tagged(_) => layout.tagged() == Some(self),
        };
        if !valid {
            return Err(conflict("布局证明与登记的来源或可信清单不符"));
        }
        Ok(())
    }
}

// 清单既约束分块几何，也逐块给出摘要；少一个或多一个都不是同一布局。
impl RangeLayout {
    pub(super) fn validate_shape(&self) -> io::Result<()> {
        // 最终 URL 必须是经过下载入口验证的规范地址。对账错误不回显它。
        let normalized = super::super::source_url(&self.final_url)?;
        if normalized != self.final_url {
            return Err(conflict("检查点的最终 URL 已失去规范身份"));
        }
        if self.source_index < 0 {
            return Err(conflict("恢复布局的来源序号无效"));
        }
        if self.length == 0 || i64::try_from(self.length).is_err() || self.chunk_size == 0 {
            return Err(conflict("检查点分块布局超出可存储范围"));
        }
        if self.strong_etag.as_deref().is_some_and(|tag| !strong_tag(tag)) {
            return Err(conflict("检查点不能使用无效的强 ETag"));
        }
        Ok(())
    }

    // 无可信清单时必须由强 ETag 证明同源版本，不能只比较长度。
    pub(super) fn proof(&self, manifest: Option<&ChunkManifest>) -> io::Result<Proof> {
        self.validate_shape()?;
        match manifest {
            Some(m)
                if (m.length, m.chunk_size) == (self.length, self.chunk_size)
                    && m.hashes.len() as u64 == self.length.div_ceil(u64::from(self.chunk_size)) =>
            {
                Ok(Proof::Manifest(hash_bytes(m.hashes.as_flattened())))
            }
            None => self.tagged().ok_or_else(|| conflict("检查点缺少可信表示")),
            _ => Err(conflict("检查点缺少可信表示或与分块清单冲突")),
        }
    }

    fn needs_update(&self, previous: &(Proof, RangeLayout), proof: Proof) -> io::Result<bool> {
        let (old_proof, saved) = previous;
        if saved == self && *old_proof == proof {
            return Ok(false);
        }
        saved.validate_shape()?;
        old_proof.check(saved, proof)?;
        // 已写入的旧块只在新布局具有可信清单、且几何未变时才能沿用。
        if !matches!(proof, Proof::Manifest(_)) || (saved.length, saved.chunk_size) != (self.length, self.chunk_size) {
            return Err(conflict("同一代不能混用不同的来源表示或分块布局"));
        }
        Ok(true)
    }

    fn tagged(&self) -> Option<Proof> {
        let tag = self.strong_etag.as_ref()?;
        // 定宽几何和序号在前。规范 URL 和合法强标签均无 NUL，两者边界明确。
        let digest = Sha256::new()
            .chain_update(self.source_index.to_le_bytes())
            .chain_update(self.length.to_le_bytes())
            .chain_update(self.chunk_size.to_le_bytes())
            .chain_update(self.final_url.as_bytes())
            .chain_update([0])
            .chain_update(tag.as_bytes())
            .finalize();
        Some(Proof::Tagged(digest.into()))
    }

    // 区间的末端由表示长度收束，确认层接受短尾块。
    pub(super) fn span(&self, offset: u64, length: u64) -> io::Result<Range<u64>> {
        let width = u64::from(self.chunk_size);
        let expected = self.length.saturating_sub(offset).min(width);
        if width == 0 || !offset.is_multiple_of(width) || expected == 0 || length != expected {
            return Err(conflict("检查点必须对应一个严格对齐的完整块"));
        }
        Ok(offset..offset + length)
    }
}

fn strong_tag(tag: &str) -> bool {
    // 重读日志时也要核对语法，弱标签、多个标签和日期不能变成 If-Range。
    let body = tag.strip_prefix('"').and_then(|tag| tag.strip_suffix('"'));
    body.is_some_and(|value| value.bytes().all(|byte| byte == b'!' || byte >= b'#' && byte != 127))
}

fn conflict(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

// 此借用在回执提交之后即释放，检查点只保存摘要。
pub(in super::super) struct Block<'a> {
    pub(in super::super) offset: u64,
    pub(in super::super) bytes: &'a [u8],
}

// 恢复结果随初始 Range 发出，网络层必须再次验证服务器表示。
#[derive(Debug)]
pub(in super::super) struct RangeResume {
    pub(in super::super) layout: RangeLayout,
    pub(in super::super) confirmed: Vec<Range<u64>>,
}

/// 恢复时同时持有固定的文件及其判定来源。每个缓冲读取前检查控制信号。
pub(in super::super) struct ResumeFile<'a> {
    pub(in super::super) file: &'a File,
    pub(in super::super) manifest: Option<&'a ChunkManifest>,
    pub(in super::super) stop: &'a dyn Fn() -> bool,
}

// 任务锁只保护回执快照，不跨越复查正文的磁盘读取。
struct SavedLayout {
    proof: Proof,
    layout: RangeLayout,
}

impl SavedLayout {
    fn snapshot(dir: &Path, slot: Slot, key: Generation) -> io::Result<Option<(Self, Vec<Row>)>> {
        let Some((proof, layout)) = read_layout(dir, slot)? else {
            // 找不到布局时，只有无同代回执才能按尚未开始处理。
            ledger::require_empty(dir, key)?;
            return Ok(None);
        };
        super::retry::check_source(dir, key, layout.source_index)?;
        let rows = read_rows(dir, slot, proof)?;
        Ok(Some((Self { proof, layout }, rows)))
    }

    fn validate_input(&self, input: &ResumeFile<'_>) -> io::Result<()> {
        let current = self.layout.proof(input.manifest)?;
        if current != self.proof {
            self.proof.check(&self.layout, current)?;
        }
        // 长度增加无法在不改变布局的前提下修复，保留对象供核对。
        if input.file.metadata()?.len() > self.layout.length {
            return Err(conflict("暂存文件超过检查点的表示长度"));
        }
        Ok(())
    }

    fn retract(&self, dir: &Path, slot: Slot, damaged: &[Row]) -> io::Result<()> {
        // 锁外复查的结果不可用于新布局，即使文件身份和代号均未改变。
        if !read_layout(dir, slot)?.is_some_and(|(p, l)| p == self.proof && l == self.layout) {
            return Err(conflict("复查期间检查点的布局已经改变"));
        }
        for row in damaged {
            ledger::retract(dir, slot, row)?;
        }
        Ok(())
    }
}

impl TransferJournal {
    /// 同一代的布局不可改变。跨来源沿用时，已确认块必须受同一份可信清单保护。
    pub(in super::super) fn begin_ranges(&self, key: Generation, proof: (&RangeLayout, Option<&ChunkManifest>)) -> io::Result<()> {
        // 调度器已验证新响应；未通过远端检查的元数据不能替换现有布局。
        let (layout, manifest) = proof;
        let proof = layout.proof(manifest)?;
        self.with_record(key, |dir, record| {
            record.writable()?;
            let slot = Slot::registered(record)?;
            super::retry::check_source(dir, key, layout.source_index)?;
            match &read_layout(dir, slot)? {
                Some(previous) if !layout.needs_update(previous, proof)? => return Ok(()),
                Some(_) => {}
                // 空布局必须没有同代回执；有孤立块时保留现场。
                None => ledger::require_empty(dir, key)?,
            }
            ledger::write_layout(dir, slot, (proof, layout))
        })
    }

    /// 定位写已经由持有暂存文件的任务完成。只有这里返回后才能推进确认字节。
    pub(in super::super) fn checkpoint(&self, key: Generation, file: &File, block: Block<'_>) -> io::Result<bool> {
        // 同步和摘要计算不持有任务锁。同步错误不会留下可重放的回执。
        file.sync_data()?;
        let file_id = identity(file)?;
        let row = Row { offset: block.offset, length: block.bytes.len() as u64, digest: hash_bytes(block.bytes) };
        self.with_record(key, |dir, record| {
            record.writable()?;
            commit_block(dir, Slot::checked(record, file_id)?, &row)
        })
    }

    /// 停止写入的任务才能读回这些字节。恢复中断时保留此前已提交的回执。
    pub(in super::super) fn resume(&self, key: Generation, input: ResumeFile<'_>) -> io::Result<Option<RangeResume>> {
        let file_id = identity(input.file)?;
        let snapshot = self.with_record(key, |dir, record| {
            let slot = Slot::checked(record, file_id)?;
            SavedLayout::snapshot(dir, slot, key)
        })?;
        let Some((saved, rows)) = snapshot else {
            return Ok(None);
        };
        saved.validate_input(&input)?;
        let (confirmed, damaged) = recheck_rows(&saved.layout, rows, &input)?;
        if !damaged.is_empty() {
            self.with_record(key, |dir, record| {
                record.writable()?;
                let slot = Slot::checked(record, file_id)?;
                saved.retract(dir, slot, &damaged)
            })?;
        }
        Ok(Some(RangeResume { layout: saved.layout, confirmed }))
    }
}

// 恢复用单独的结果保存少量损坏回执，结构非法时不撤销任何块。
fn recheck_rows(layout: &RangeLayout, rows: Vec<Row>, input: &ResumeFile<'_>) -> io::Result<(Vec<Range<u64>>, Vec<Row>)> {
    let mut confirmed = Vec::new();
    let mut damaged = Vec::new();
    for row in rows {
        // 先验证几何再换算索引，非法偏移不能被向下取整到邻块。
        let span = layout.span(row.offset, row.length)?;
        let index = span.start / u64::from(layout.chunk_size);
        let index = usize::try_from(index).map_err(|_| conflict("分块索引超出支持范围"))?;
        // 有外部摘要时必须同时通过两种验证，不能只信任已保存的本地值。
        let expected = input.manifest.and_then(|m| m.hashes.as_slice().get(index));
        if input.manifest.is_some() && expected.is_none() {
            return Err(conflict("对应的可信分块摘要缺失"));
        }
        if still_matches(input, span.clone(), (&row.digest, expected))? {
            confirmed.push(span);
        } else {
            damaged.push(row);
        }
    }
    Ok((confirmed, damaged))
}

fn still_matches(input: &ResumeFile<'_>, span: Range<u64>, digests: (&[u8; 32], Option<&[u8; 32]>)) -> io::Result<bool> {
    let digest = match hash_span(input.file, span, input.stop) {
        Ok(actual) => actual,
        // 文件截短时只撤销与缺失的数据相交的确认块，其他错误留给恢复流程。
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
        Err(error) => return Err(error),
    };
    let (recorded, trusted) = digests;
    Ok(digest == *recorded && trusted.is_none_or(|value| digest == *value))
}
