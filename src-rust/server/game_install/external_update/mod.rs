//! 外部更新只写冻结目标中的成员；清单以外的文件既不扫描也不删除。

mod disk;
mod media;
mod publish;
mod repair;
mod slots;
mod sources;
#[cfg(test)]
mod tests;

use super::manifest::{Install, Plan};
use disk::{Anchor, Location, Preimage, Table, Target};
pub(super) use media::StagedMedia;
pub(crate) use media::{Media, media_high_water};
pub(crate) use publish::publish;
pub(super) use repair::{
    RepairScan, check_missing, contains_repair_target, publish_missing, repair_scan, same_repair_targets, verify_repaired,
};
use serde::{Deserialize, Serialize};
pub(crate) use slots::finish;
use sources::Sources;
use std::{fs::File, io};

// 进度同时包含清单文件计数与当前文件读量，不能把两种单位混用。
pub(super) type FileProgress<'a> = &'a mut dyn FnMut(usize, usize, &str, u64, u64);

// 仅保存改动及所需的原始传输序号；未改动文件仍由完整冻结计划约束。
#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Delta {
    pub(crate) changes: Vec<Change>,
    pub(crate) assets: Vec<usize>,
    pub(crate) download_bytes: u64,
}

#[derive(Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Change {
    pub(crate) path: String,
    pub(crate) index: usize,
    preimage: Option<Preimage>,
    // 缺失的叶子也须固定已有祖先，不能移到以后换入的同名树。
    anchor: Anchor,
}

// 对状态页只公开类型，不把本地 inode 或摘要送入 IPC。
impl Change {
    pub(crate) fn is_replacement(&self) -> bool {
        self.preimage.is_some()
    }
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

// 同名文件可能在散列后被换走；保留系统错误类型，让工人仍能区分变化与中断。
fn at(path: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{path}：{error}"))
}

fn mark(plan: &Plan, index: usize, needed: &mut [bool]) -> io::Result<()> {
    let Install::Blocks { files, .. } = &plan.install else {
        if Sources::new(plan).download(index).is_some() {
            needed[index] = true;
        }
        return Ok(());
    };
    // 一个压缩块可重复出现，也可被几个不同的目标文件共同引用。
    for block in &files[index].blocks {
        *needed.get_mut(block.asset).ok_or_else(|| invalid("冻结压缩块编号无效"))? = true;
    }
    Ok(())
}

// 每项只在定位、散列和授权证据都处理成功后推进文件计数。
fn visit<T>(
    (done, total, path): (usize, usize, &str),
    report: FileProgress<'_>,
    inspect: impl FnOnce(&mut dyn FnMut(u64, u64)) -> io::Result<T>,
) -> io::Result<T> {
    let mut last = (0, 0);
    let result = inspect(&mut |read, size| {
        last = (read, size);
        report(done, total, path, read, size);
    })
    .map_err(|error| at(path, error))?;
    report(done + 1, total, path, last.0, last.1);
    Ok(result)
}

fn difference(root: &File, (index, target): (usize, Target<'_>), report: &mut dyn FnMut(u64, u64)) -> io::Result<Option<Change>> {
    let place = Location::locate(root, target.path)?;
    let (matches, preimage) = target.inspect((root, &place), true, report)?;
    if matches {
        return Ok(None);
    }
    let change = Change { path: target.path.to_owned(), index, preimage, anchor: place.anchor()? };
    Ok(Some(change))
}

// 只读取目标列举的名称，预览不创建目录，也不扫描存档等其他成员。
pub(crate) fn scan(root: &File, plan: &Plan, report: &mut dyn FnMut(usize, usize, &str, u64, u64)) -> io::Result<Delta> {
    let mut changes = Vec::new();
    // 位表只含冻结原序号，不复制大型清单的路径或把重复引用计入下载量。
    let sources = Sources::new(plan);
    let mut needed = vec![false; sources.slots()];
    let table = Table::new(plan)?;
    let total = table.len();
    for (done, (index, target)) in table.iter().enumerate() {
        visit((done, total, target.path), report, |report| {
            if let Some(change) = difference(root, (index, target), report)? {
                mark(plan, index, &mut needed)?;
                changes.push(change);
            }
            Ok(())
        })?;
    }
    // 冻结表顺序在恢复和分页中始终稳定；下载位表同时保留原资产顺序。
    let assets: Vec<_> = needed.into_iter().enumerate().filter_map(|(index, take)| take.then_some(index)).collect();
    let download_bytes = sources.bytes(&assets)?;
    Ok(Delta { changes, assets, download_bytes })
}

// 完成只看路径与官方摘要，不要求曾经发布过的 inode 在任何历史记录中。
fn verify_target(root: &File, target: &Target<'_>, report: &mut dyn FnMut(u64, u64)) -> io::Result<()> {
    let place = Location::locate(root, target.path)?;
    if !target.inspect((root, &place), false, report)?.0 {
        return Err(invalid("外部文件与冻结更新目标不符"));
    }
    Ok(())
}

pub(crate) fn verify(root: &File, plan: &Plan, report: &mut dyn FnMut(usize, usize, &str, u64, u64)) -> io::Result<()> {
    // 预览时没变的文件也可能在下载期间被其他程序修改，不能只复查改动。
    let table = Table::new(plan)?;
    let total = table.len();
    table
        .iter()
        .enumerate()
        .try_for_each(|(done, (_, target))| visit((done, total, target.path), report, |report| verify_target(root, &target, report)))
}
