//! 一块一回执。热路径只查这一块，不遍历同代的其他回执。

mod inspection;

use super::{
    Generation, Identity, invalid,
    metadata::Record,
    ranges::{Proof, RangeLayout},
};
use crate::server::{
    filesystem::{descriptor, open_existing, storage_volume},
    task_cache as cache,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

pub(super) use inspection::{inspect, inspect_leaves};

// 同一目录会保留多代文件；
// 固定任务、代号和暂存文件身份后才能消费回执。
#[derive(Clone, Copy)]
pub(super) struct Slot {
    key: Generation,
    file: Identity,
}

impl Slot {
    pub(super) fn registered(record: &Record) -> io::Result<Self> {
        let stage = record.stage.as_ref().ok_or_else(|| invalid("尚未登记暂存文件"))?;
        Ok(Self { key: record.key, file: stage.data })
    }

    pub(super) fn checked(record: &Record, file: &File) -> io::Result<Self> {
        // 调用者持有的文件描述符必须指向原始暂存文件，而不仅是同一路径。
        let slot = Self::registered(record)?;
        if !storage_volume::matches(file, slot.file)? {
            return Err(invalid("固定文件的身份与检查点登记不符"));
        }
        Ok(slot)
    }

    fn load_entry<T: DeserializeOwned>(self, dir: &Path, name: &str) -> io::Result<Option<(Proof, T)>> {
        let Some(entry) = read_entry::<T>(dir, name)? else {
            return Ok(None);
        };
        // 文件名只用于查找；把别的任务的回执搬到这里不能取得相同的身份。
        if entry.key != self.key || entry.file != self.file {
            return Err(invalid("检查点的任务、代号或文件身份不符"));
        }
        Ok(Some((entry.proof, entry.value)))
    }

    fn store_entry<T: Serialize>(self, dir: &Path, name: &str, (proof, value): (Proof, &T)) -> io::Result<()> {
        cache::write_json(dir, name, &Entry { key: self.key, file: self.file, proof, value })
    }
}

// 损坏和非普通条目只隔离本任务；
// 真正的文件系统 I/O 错误仍原样上报。
fn read_entry<T: DeserializeOwned>(dir: &Path, name: &str) -> io::Result<Option<Entry<T>>> {
    match cache::read_json(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof || (e.kind() == io::ErrorKind::Other && e.raw_os_error().is_none()) => {
            Err(invalid("检查点不完整或不是普通文件"))
        }
        result => result,
    }
}

// 布局与回执使用同一信封；证明绑定来源，文件身份绑定已同步的正文。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry<T> {
    key: Generation,
    file: Identity,
    proof: Proof,
    value: T,
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    // 摘要覆盖这个完整区间，不允许将它拆成多个独立确认。
    pub(super) offset: u64,
    pub(super) length: u64,
    pub(super) digest: [u8; 32],
}

fn layout_name(key: Generation) -> String {
    format!("layout-{}.json", key.number)
}

fn block_name(key: Generation, offset: u64) -> String {
    format!("block-{}-{offset}.json", key.number)
}

pub(super) fn read_layout(dir: &Path, slot: Slot) -> io::Result<Option<(Proof, RangeLayout)>> {
    slot.load_entry(dir, &layout_name(slot.key))
}

pub(super) fn write_layout(dir: &Path, slot: Slot, layout: (Proof, &RangeLayout)) -> io::Result<()> {
    slot.store_entry(dir, &layout_name(slot.key), layout)
}

// 只枚举已固定的任务目录；所有内容经缓存安全读取入口打开。
fn visit(dir: &Path, visit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    visit_at(&open_existing(dir)?, visit)
}

fn visit_at(parent: &File, mut visit: impl FnMut(&str) -> io::Result<()>) -> io::Result<()> {
    for entry in fs::read_dir(descriptor(parent))? {
        // 日志键均为 ASCII；目录内不能表示为字符串的名字不属于此协议。
        let name = entry?.file_name();
        if let Some(name) = name.to_str() {
            visit(name)?;
        }
    }
    Ok(())
}

fn number(text: &str) -> Option<u64> {
    // 只认规范的十进制名字，避免前导零、正号等别名参与归属判定。
    if text.len() > 1 && text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse::<u64>().ok()
}

// 保留枚举时的原名；读取及受控删除均使用同一个已解析的目录项。
struct BlockName<'a> {
    name: &'a str,
    generation: i64,
    offset: u64,
}

impl<'a> BlockName<'a> {
    fn from_name(name: &'a str) -> Option<Self> {
        let (generation, offset) = name.strip_prefix("block-")?.strip_suffix(".json")?.split_once('-')?;
        Some(Self { name, generation: i64::try_from(number(generation)?).ok()?, offset: number(offset)? })
    }

    // 枚举与读取不是一个文件系统操作；
    // 已发现的条目消失不能解释为尚未确认。
    fn load_row(&self, dir: &Path, slot: Slot, layout: Proof) -> io::Result<Row> {
        let (proof, row) = slot.load_entry::<Row>(dir, self.name)?.ok_or_else(|| invalid("检查点在读取时消失"))?;
        if !layout.accepts(proof) {
            return Err(invalid("检查点不属于同一来源表示"));
        }
        if row.offset != self.offset {
            return Err(invalid("检查点的偏移与文件名不符"));
        }
        Ok(row)
    }

    fn discard_row(&self, dir: &Path, layout: &Entry<RangeLayout>) -> io::Result<()> {
        if owned::<Row>(dir, self.name)?.is_some_and(|row| layout.owns_row(row, self.offset)) {
            cache::remove_file(dir, self.name)?;
        }
        Ok(())
    }
}

// 只有开始使用或恢复一代时枚举；
// 孤立块不能在布局丢失后被套上新的来源证明。
pub(super) fn require_empty(dir: &Path, key: Generation) -> io::Result<()> {
    visit(dir, |name| {
        if BlockName::from_name(name).is_some_and(|block| block.generation == key.number) {
            return Err(invalid("已有检查点的布局缺失"));
        }
        Ok(())
    })
}

pub(super) fn read_rows(dir: &Path, slot: Slot, layout: Proof) -> io::Result<Vec<Row>> {
    let mut rows = Vec::new();
    visit(dir, |name| {
        let Some(block) = BlockName::from_name(name) else {
            return Ok(());
        };
        if block.generation == slot.key.number {
            rows.push(block.load_row(dir, slot, layout)?);
        }
        Ok(())
    })?;
    // 目录遍历无序；恢复按偏移重读，不能依赖文件系统的枚举顺序。
    rows.sort_unstable_by_key(|row| row.offset);
    Ok(rows)
}

pub(super) fn commit_block(dir: &Path, slot: Slot, row: &Row) -> io::Result<bool> {
    let (proof, layout) = read_layout(dir, slot)?.ok_or_else(|| invalid("未登记分块布局"))?;
    layout.span(row.offset, row.length)?;
    let name = block_name(slot.key, row.offset);
    // 完全相同的回执表示幂等重放；有冲突时绝不覆盖已提交的证据。
    if let Some((origin, saved)) = slot.load_entry::<Row>(dir, &name)? {
        return if proof.accepts(origin) && &saved == row { Ok(false) } else { Err(invalid("已有不同的整块回执")) };
    }
    // 这时正文已同步。强杀此处必须使新回执不可见；
    // 写入或目录同步错误都不报告进度。
    #[cfg(test)]
    super::crash_tests::halt_before_checkpoint_commit();
    slot.store_entry(dir, &name, (proof, row))?;
    Ok(true)
}

pub(super) fn retract(dir: &Path, slot: Slot, row: &Row) -> io::Result<()> {
    let name = block_name(slot.key, row.offset);
    // 重读正文在任务锁外进行；撤销前须确认这仍是同一份回执。
    if !slot.load_entry::<Row>(dir, &name)?.is_some_and(|(_, saved)| &saved == row) {
        return Err(invalid("复查期间检查点已经改变"));
    }
    cache::remove_file(dir, &name)
}

// 清理不把匹配前缀的名字当作所有权；
// 无法解析的文件、符号链接及未来代均原样保留。
fn owned<T: DeserializeOwned>(dir: &Path, name: &str) -> io::Result<Option<Entry<T>>> {
    match read_entry(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(None),
        result => result,
    }
}

fn layout_number(name: &str) -> Option<i64> {
    let text = name.strip_prefix("layout-")?.strip_suffix(".json")?;
    i64::try_from(number(text)?).ok().filter(|n| *n > 0)
}

// 重放只检查是否可能是下载账本名称，不能把这个判断当作已知布局或块的归属。
pub(super) fn journal_name(name: &str) -> bool {
    layout_number(name).is_some() || BlockName::from_name(name).is_some()
}

fn layout_key(name: &str, limit: Generation) -> Option<Generation> {
    let number = layout_number(name)?;
    // 初始代没有暂存正文；未来代即使与当前任务同名也不能纳入本次清理。
    (number <= limit.number).then_some(Generation { number, ..limit })
}

fn owned_layouts(dir: &Path, key: Generation) -> io::Result<Vec<Entry<RangeLayout>>> {
    let mut layouts = Vec::new();
    visit(dir, |name| {
        let Some(expected) = layout_key(name, key) else {
            return Ok(());
        };
        let Some(entry) = owned::<RangeLayout>(dir, name)? else {
            return Ok(());
        };
        // 不可信的布局不能充当删除其他文件的授权。
        if entry.key == expected && entry.value.validate_shape().is_ok() && entry.proof.check(&entry.value, entry.proof).is_ok() {
            layouts.push(entry);
        }
        Ok(())
    })?;
    layouts.sort_unstable_by_key(|e| e.key.number);
    Ok(layouts)
}

impl Entry<RangeLayout> {
    fn owns_row(&self, row: Entry<Row>, offset: u64) -> bool {
        // 同代号不足以证明归属：回执还要对应同一文件、来源和合法的块边界。
        row.key == self.key
            && row.file == self.file
            && row.value.offset == offset
            && self.proof.accepts(row.proof)
            && self.value.span(offset, row.value.length).is_ok()
    }
}

pub(super) fn discard(dir: &Path, key: Generation) -> io::Result<()> {
    // 先删除与布局互证的回执，再删除布局；中途退出仍可重复清理。
    let layouts = owned_layouts(dir, key)?;
    visit(dir, |name| {
        let Some(block) = BlockName::from_name(name) else {
            return super::retry::discard(dir, key, name);
        };
        let Ok(index) = layouts.binary_search_by_key(&block.generation, |e| e.key.number) else {
            return Ok(());
        };
        block.discard_row(dir, &layouts[index])
    })?;
    for layout in layouts {
        cache::remove_file(dir, &layout_name(layout.key))?;
    }
    Ok(())
}
