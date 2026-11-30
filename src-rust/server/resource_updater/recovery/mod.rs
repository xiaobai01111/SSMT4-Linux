//! 活动文件和恢复日志分别持久化，只能在持有同一资源根锁时判断组合状态。
//! 离线检查只核对发布能否重放，不推进日志，也不从缓存伪造活动账本。

#[cfg(test)]
pub(super) mod probe;
#[cfg(test)]
pub(super) mod tests;

use super::{
    cache,
    disk::Disk,
    journal::{self, Pending, Phase},
    manifest::PACKAGE,
};
use crate::server::{
    config::{DATABASE_FILE, check_storage_database},
    database::Database,
    filesystem::{descriptor, open_existing},
    metadata::resources,
};
use rusqlite::{Connection, OpenFlags};
use std::{fs::File, io, path::Path};

/// 正常读写须等恢复返回；有矛盾的记录和活动文件保留，供诊断和人工处理。
pub(super) fn recover(disk: &Disk, db: &mut Database) -> io::Result<()> {
    let Some(pending) = Pending::load(disk)? else {
        return Ok(());
    };
    require_initialization(db.connection().map_err(io::Error::other)?)?;
    pending.intent.verify(disk)?;
    let actual = pending.intent.observe(disk)?;
    reconcile(disk, pending, actual)
}

fn require_initialization(connection: &Connection) -> io::Result<()> {
    // missing 也证明曾初始化；未初始化的安装不能接管孤立的缓存文件。
    const MARKER: &str = "SELECT EXISTS(SELECT 1 FROM main.resource_ledger WHERE id=1 AND phase IN ('ready','missing'))";
    let initialized = connection
        .query_row(MARKER, [], |row| row.get::<_, bool>(0))
        .map_err(|e| io::Error::other(format!("读取资源账本初始化标记：{e}")))?;
    if !initialized {
        return Err(journal::conflict("Resource", "发布日志缺少已完成的账本初始化记录"));
    }
    Ok(())
}

// 只读连接与当前活动布局绑定，未验证的发布日志不应延迟报告资源损坏。
pub(in crate::server) fn manifest_publication(data: &File, root: &File, config: &Path) -> io::Result<bool> {
    let Some(cache) = cache::recovery_dir(data)? else { return Ok(false) };
    let disk = Disk::snapshot(root, cache)?;
    let Some(pending) = Pending::load(&disk)? else { return Ok(false) };
    // 启动后正常恢复仍要遵守同一初始化屏障；孤立日志不是已发布状态。
    let config = open_existing(config)?;
    check_storage_database(&config)?;
    let db =
        Connection::open_with_flags(descriptor(&config).join(DATABASE_FILE), OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(io::Error::other)?;
    require_initialization(&db)?;
    pending.intent.verify(&disk)?;
    let actual = pending.intent.observe(&disk)?;
    match (pending.phase(), actual) {
        (Phase::Prepared, Phase::Prepared) | (Phase::Manifest | Phase::Ledger, Phase::Ledger) => Ok(false),
        (Phase::Prepared | Phase::Manifest, Phase::Manifest) => {
            let ledger = super::ledger::Ledger::from_bytes(pending.intent.new_ledger.as_bytes())?;
            resources::tree_value(root, Some((&pending.intent.path, pending.intent.new_manifest.as_bytes(), &ledger)))?;
            Ok(true)
        }
        _ => Err(journal::conflict("Resource", "发布阶段与当前文件不一致")),
    }
}

// actual 来自两份活动文件的字节核对，不是日志自述的进度。
fn reconcile(disk: &Disk, mut pending: Pending, actual: Phase) -> io::Result<()> {
    match (pending.phase(), actual) {
        // 尚未改名则撤销意图；两份文件均落盘时只需结清记录。
        (Phase::Prepared, Phase::Prepared) | (Phase::Ledger, Phase::Ledger) => pending.clear(disk),
        (Phase::Prepared, Phase::Manifest) => {
            // 进程可能死于改名与目录同步之间，阶段提交前须补做同步。
            disk.sync_published(&pending.intent.path)?;
            pending.advance(disk, Phase::Manifest)?;
            journal::publish_ledger(disk, pending)
        }
        (Phase::Manifest, Phase::Manifest) => journal::publish_ledger(disk, pending),
        (Phase::Manifest, Phase::Ledger) => {
            disk.sync_published(PACKAGE)?;
            journal::close_ledger(disk, pending)
        }
        _ => Err(journal::conflict(&pending.intent.path, "发布日志阶段与已核对的活动文件状态不相符")),
    }
}
