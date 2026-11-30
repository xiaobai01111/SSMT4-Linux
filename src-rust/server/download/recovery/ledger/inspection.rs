//! 缓存盘点读取已交付的回执，
//! 不启动续传、重算正文或撤回损坏的检查点。

use super::super::{DownloadSpec, retry};
use super::{BlockName, Entry, Generation, RangeLayout, Record, Row, Slot, cache, invalid, layout_key, visit_at};
use serde::de::DeserializeOwned;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, BufReader},
};

pub(in super::super) fn inspect(
    dir: &File,
    pair: (&Record, &DownloadSpec),
    observe: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    inspect_leaves::<false>(dir, pair, observe)
}

// 退役只登记可证明的单件；常规盘点仍须报告当前代冲突，不让坏回执放开介质。
pub(in super::super) fn inspect_leaves<const RETIRING: bool>(
    dir: &File,
    (record, spec): (&Record, &DownloadSpec),
    mut observe: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    let slot = Slot::registered(record)?;
    let mut layouts = BTreeMap::new();
    // 先识别布局，避免回执碰巧排在布局之前时把它误认成孤立文件。
    visit_at(dir, |leaf| {
        let Some(key) = layout_key(leaf, slot.key) else {
            return Ok(());
        };
        let result = inspected_layout(dir, (slot, key), (spec, leaf));
        if let Some((file, layout)) = evidence(result, RETIRING)? {
            layouts.insert(key.number, layout);
            observe(leaf, &file)?;
        }
        Ok(())
    })?;
    visit_at(dir, |leaf| {
        let result = inspect_block(dir, slot.key, (&layouts, leaf));
        if let Some(file) = evidence(result, RETIRING)? {
            observe(leaf, &file)?;
        }
        Ok(())
    })
}

fn evidence<T>(result: io::Result<Option<T>>, retiring: bool) -> io::Result<Option<T>> {
    if retiring {
        return Ok(crate::server::game_install::retire::candidate(result)?.flatten());
    }
    result
}

fn inspected_layout(
    dir: &File,
    (slot, key): (Slot, Generation),
    (spec, name): (&DownloadSpec, &str),
) -> io::Result<Option<(File, Entry<RangeLayout>)>> {
    let current = key == slot.key;
    let checked = pinned_entry::<RangeLayout>(dir, name).and_then(|entry| {
        let Some((file, layout)) = entry else {
            return Ok(None);
        };
        layout.inspect_owner((slot, key), spec)?;
        // 旧代的暂存位置可能已丢失；
        // 重试记录仍可证明这代曾经交付。
        if !current {
            retry::inspect(dir, key, spec.sources.len())?;
        }
        Ok(Some((file, layout)))
    });
    preserve_old(checked, current)
}

fn inspect_block(dir: &File, key: Generation, (layouts, leaf): (&BTreeMap<i64, Entry<RangeLayout>>, &str)) -> io::Result<Option<File>> {
    let Some(block) = BlockName::from_name(leaf) else {
        return Ok(None);
    };
    // 当前代缺少布局表示恢复不完整，
    // 旧代则可能已被按顺序结清。
    let current = block.generation == key.number;
    let Some(layout) = layouts.get(&block.generation) else {
        return if current { Err(invalid("已有检查点的布局缺失")) } else { Ok(None) };
    };
    let checked = pinned_entry::<Row>(dir, leaf).and_then(|entry| {
        let Some((file, row)) = entry else {
            return Ok(None);
        };
        if !layout.owns_row(row, block.offset) {
            return Err(invalid("检查点的范围或文件身份与布局不符"));
        }
        Ok(Some(file))
    });
    preserve_old(checked, current)
}

// 无法核对的旧代原样保留。
// 当前代矛盾和真实文件系统故障仍明确上报。
fn preserve_old<T>(result: io::Result<Option<T>>, current: bool) -> io::Result<Option<T>> {
    match result {
        Err(e) if !current && matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => Ok(None),
        other => other,
    }
}

fn pinned_entry<T: DeserializeOwned>(dir: &File, name: &str) -> io::Result<Option<(File, Entry<T>)>> {
    let Some(file) = cache::open_record(dir, name.as_ref())? else {
        return Ok(None);
    };
    // 解析和计量都作用于同一个 inode，
    // 扫描时日志名仍可能被原子替换。
    let entry = serde_json::from_reader(BufReader::new(&file))?;
    Ok(Some((file, entry)))
}

impl Entry<RangeLayout> {
    fn inspect_owner(&self, (slot, key): (Slot, Generation), spec: &DownloadSpec) -> io::Result<()> {
        let expected = self.value.proof(spec.chunks.as_ref())?;
        self.proof.check(&self.value, expected)?;
        // 同一代的根凭据来自 transfer.json，
        // 旧代的正文不能借当前 inode 取得资格。
        if self.key != key || (key == slot.key) != (self.file == slot.file) {
            return Err(invalid("检查点的任务、代号或暂存身份不符"));
        }
        if !usize::try_from(self.value.source_index).is_ok_and(|index| index < spec.sources.len()) {
            return Err(invalid("检查点的来源与原请求不符"));
        }
        Ok(())
    }
}
