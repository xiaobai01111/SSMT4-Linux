//! 类别锁保护收据和目标路径；任务目录锁保护活动状态；最后才取得短期数据库写锁。

use super::{DownloadJob, Journal, Kind, Store, history};
use crate::server::{
    database::{Database, DatabaseResult},
    metadata::{self, Item},
    proton::installation_recovery,
};
use rusqlite::Transaction;
use std::io;

fn mismatch() -> io::Error {
    io::Error::other("安装登记与正在发布的任务不符")
}

// 此检查只授权预留。真正提交时仍需重新检查日志与历史，不能缓存本次裁决。
// 已结的历史不足以授权新的文件发布。
pub(in crate::server::proton) fn require_publication(kind: Kind, release: &str, id: i64) -> io::Result<()> {
    let mut store = Store::for_user()?;
    if store.active(id)?.is_some_and(|held| held.publishes(kind, release)) {
        return Ok(());
    }
    Err(mismatch())
}

// 回执可能已落库但操作意图尚未移除。只有同一发布能够重放安装事务。
fn recorded(done: Option<DownloadJob>, kind: Kind, release: &str) -> io::Result<bool> {
    let Some(row) = done else { return Ok(false) };
    if row.component(kind, release) && row.phase == "complete" { Ok(true) } else { Err(mismatch()) }
}

// 有历史时只重放安装登记，没有历史时才将当前活动任务交给同一事务。
fn pending(held: Option<&Journal>, recorded: bool) -> io::Result<Option<&Journal>> {
    if recorded {
        return Ok(None);
    }
    held.map(Some).ok_or_else(mismatch)
}

// 进入这里之前调用方已经按类别锁提交并同步物理安装收据。
pub(in crate::server::proton) fn complete_publication(
    kind: Kind,
    (release, id): (&str, i64),
    install: impl FnOnce(&Transaction<'_>) -> DatabaseResult<Option<Item>>,
) -> io::Result<()> {
    let mut store = Store::for_user()?;
    let held = Journal::find(&store.root, id)?;
    if held.as_ref().is_some_and(|j| !j.publishes(kind, release)) {
        return Err(mismatch());
    }
    // 已有历史只接受同一成功发布的重放；
    // 无活动日志且无既有历史不能凭空创建成功记录。
    let recorded = recorded(history::lookup(store.connection()?, id)?, kind, release)?;
    let pending = pending(held.as_ref(), recorded)?;
    // 事务失败保留日志；提交后无论确认结果如何都只按回执退役，不再派发下载。
    let staged = store.db.write_transaction(|tx| stage(tx, pending, install)).map_err(io::Error::other)?;
    let protection = staged.map_or(Ok(()), |(id, item)| finish(&store.db, (id, item)));
    if let Some(j) = held {
        j.retire(&store.root, true);
    }
    // 只有安装登记和成功历史一起提交后通知；已有同一成功历史的恢复不重复触发。
    if !recorded {
        crate::logging::business::phase(kind.directory(), (id, None), ("publishing", "complete", None));
        crate::server::cache_management::settled(crate::server::cache_management::Source::Proton);
    }
    protection
}

fn stage(
    tx: &Transaction<'_>,
    pending: Option<&Journal>,
    install: impl FnOnce(&Transaction<'_>) -> DatabaseResult<Option<Item>>,
) -> DatabaseResult<Option<(String, Item)>> {
    let installation = install(tx)?;
    if let Some(journal) = pending {
        history::insert(tx, &journal.job, ("complete", None))?;
    }
    let Some(item) = installation else { return Ok(None) };
    let change = metadata::prepare_change((&item.kind, &item.key), None, Some(&item.value))?;
    Ok(change.map(|id| (id, item)))
}

// 安装登记和终态在业务库里同时提交，恢复回执只核对已提交的安装登记。
fn finish(db: &Database, (id, item): (String, Item)) -> io::Result<()> {
    let conn = db.read_connection().map_err(io::Error::other).map_err(metadata::unprotected)?;
    let actual = installation_recovery::publication_value(conn, &item).map_err(metadata::unprotected)?;
    metadata::finish(Some(id), actual.as_ref())
}
