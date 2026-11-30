//! 每次发布在同一资源根锁内完成，持久记录先于活动文件改名。

mod intent;
mod record;
#[cfg(test)]
mod tests;

#[cfg(test)]
use super::recovery::probe;
use super::{Store, disk::Disk, manifest::PACKAGE};
use crate::server::metadata::{self, resources};
use crate::server::resource_version::ResourceVersion;
use intent::Intent;
pub(super) use record::{Pending, discard, exists};
use serde::{Deserialize, Serialize};
use std::io;

/// 阶段可指恢复文件已确认的进度，也可指由活动文件独立核验的进度。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[repr(u8)]
pub(super) enum Phase {
    Prepared = 1,
    Manifest = 2,
    Ledger = 3,
}

/// 同一 Store 的缓存账本只在磁盘、账本和日志均已结清时切换。
/// 预检只给出候选版本，落盘前仍须核对活动账本与清单。
pub(super) fn publish(store: &mut Store, path: &str, candidate: (&[u8], ResourceVersion)) -> io::Result<()> {
    ensure_empty(&store.disk)?;
    let Some((intent, ledger)) = Intent::draft(store, path, candidate)? else {
        return Ok(());
    };
    // 可信投影涵盖索引和受影响子项的依赖，候选不能只验证单个 TOML。
    let change = if store.disk.data().is_ok() && metadata::initialized()? {
        let before = resources::tree_value(store.disk.root(), None)?;
        let after = resources::tree_value(store.disk.root(), Some((path, intent.new_manifest.as_bytes(), &ledger)))?;
        resources::prepare_tree(before.as_ref(), after.as_ref())?
    } else {
        None
    };
    let mut pending = Pending::begin(&store.disk, intent)?;
    // 后续错误都保留意图，允许下次打开时检查改名是否实际完成。
    #[cfg(test)]
    probe::hit(probe::INTENT)?;
    store.disk.replace(path, pending.intent.new_manifest.as_bytes())?;
    #[cfg(test)]
    probe::hit(probe::MANIFEST)?;
    pending.advance(&store.disk, Phase::Manifest)?;
    #[cfg(test)]
    probe::hit(probe::MANIFEST_PHASE)?;
    publish_ledger(&store.disk, pending)?;
    // 此时两次改名、相应同步与日志结清均已完成，才允许推进恢复点。
    store.ledger = ledger;
    if change.is_some() {
        resources::tree_value(store.disk.root(), None)
            .and_then(|actual| metadata::finish(change, actual.as_ref()))
            .map_err(metadata::unprotected)?;
    }
    Ok(())
}
// 活动文件只有前态、局部后态和完整后态；恢复不接受不相干的字节组合。

pub(super) fn publish_ledger(disk: &Disk, pending: Pending) -> io::Result<()> {
    // 两次改名均由 Disk 同步文件和父目录。阶段落后于活动文件时保留恢复依据。
    disk.replace(PACKAGE, pending.intent.new_ledger.as_bytes())?;
    #[cfg(test)]
    probe::hit(probe::LEDGER)?;
    close_ledger(disk, pending)
}

// 正常发布和恢复均在账本确定落盘后更新阶段，再单独删除记录。
pub(super) fn close_ledger(disk: &Disk, mut pending: Pending) -> io::Result<()> {
    pending.advance(disk, Phase::Ledger)?;
    #[cfg(test)]
    probe::hit(probe::LEDGER_PHASE)?;
    pending.clear(disk)
}

fn ensure_empty(disk: &Disk) -> io::Result<()> {
    if exists(disk)? {
        return Err(conflict("Resource", "存在待恢复的发布，请重新打开活动资源"));
    }
    Ok(())
}

pub(super) fn conflict(path: &str, reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("{path}：{reason}"))
}
