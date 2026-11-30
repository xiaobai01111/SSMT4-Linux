//! 批次日志处于活动卷上；已发布后态可重试同步，其他任何变化要求重新检查。

use super::{Item, invalid};
use std::{fs::File, io};

mod files;
mod journal;
mod verify;

// 布局独占和资源目录锁由调用方负责，日志操作不反向获取 Metadata 锁。
pub(super) fn resumable(root: &File, item: &Item) -> io::Result<bool> {
    Ok(journal::load_active(root, item)?.is_some())
}

// 后态已发布时只补同步；否则只有仍为同一原件的前态可以继续发布。
fn publish_one((root, directory): (&File, &File), item: &Item, (index, swap): (usize, &journal::Swap)) -> io::Result<()> {
    let current = files::read_original(root, item, &swap.path)?;
    if verify::reached(swap, current.as_ref()) {
        return files::sync_published(root, item, &swap.path);
    }
    if current != swap.before {
        return Err(verify::changed());
    }
    let source = if swap.after.is_some() { Some(files::staged(directory, "after", index)?.ok_or_else(invalid)?) } else { None };
    files::publish(root, item, (&swap.path, source))?;
    // 全组完成前逐文件回读，不能仅凭改名成功归档日志。
    let actual = files::read_original(root, item, &swap.path)?;
    if !verify::reached(swap, actual.as_ref()) {
        return Err(io::Error::other("Resource file did not match its staged recovery value"));
    }
    Ok(())
}

pub(super) fn apply(root: &File, item: &Item) -> io::Result<()> {
    let (directory, journal) = match journal::load_active(root, item)? {
        Some(active) => active,
        None => journal::snapshot(root, item)?,
    };
    for file in journal.files.iter().enumerate() {
        publish_one((root, &directory), item, file)?;
    }
    // 私有原件只有在所有文件回读确认后才从活动日志改名归档。
    journal::finish(root, item, &journal)
}

#[cfg(test)]
mod tests;
