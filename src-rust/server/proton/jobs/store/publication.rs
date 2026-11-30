//! 类别锁保护收据和目标路径；任务目录锁保护活动状态；最后才取得短期数据库写锁。

use super::{DownloadJob, Journal, Kind, Store, history};
use crate::server::{
    database::{Database, DatabaseResult},
    metadata::{self, Delta, Item, history as archive},
    proton::installation_recovery,
};
use rusqlite::Transaction;
use serde_json::Value;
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
    let terminal = Terminal { id, pending };
    let staged = store.db.write_transaction(|tx| terminal.stage(tx, install)).map_err(io::Error::other)?;
    let protection = terminal.finish(&store.db, staged);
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

// 没有活动日志的重放不生成另一份下载历史，但仍可能提交缺失的安装登记。
struct Terminal<'a> {
    id: i64,
    pending: Option<&'a Journal>,
}

struct Staged {
    change: Option<String>,
    installed: Option<Item>,
}

impl Terminal<'_> {
    fn history(&self, db: &Transaction<'_>, tracked: bool) -> io::Result<Option<Value>> {
        tracked.then(|| archive::capture_key(db, self.id)).transpose().map(Option::flatten)
    }

    fn stage(
        &self,
        tx: &Transaction<'_>,
        install: impl FnOnce(&Transaction<'_>) -> DatabaseResult<Option<Item>>,
    ) -> DatabaseResult<Staged> {
        let tracked = self.pending.is_some() && metadata::initialized()?;
        let before = self.history(tx, tracked)?;
        let installed = install(tx)?;
        // 插入触发器会结算阶段和可见索引，归档须在其执行后重新投影。
        self.pending.map(|journal| history::insert(tx, &journal.job, ("complete", None))).transpose()?;
        self.prepare_archive(tx, (tracked, before.as_ref(), installed.as_ref()))
            .map(|change| Staged { change, installed })
            .map_err(Into::into)
    }

    fn prepare_archive(
        &self,
        tx: &Transaction<'_>,
        (tracked, before, installed): (bool, Option<&Value>, Option<&Item>),
    ) -> io::Result<Option<String>> {
        // 首次运行在恢复库尚未建立时不会人为生成待确认变更。
        if !tracked && installed.is_none() {
            return Ok(None);
        }
        let after = self.history(tx, tracked)?;
        let key = self.id.to_string();
        let terminal = Delta { kind: archive::DOWNLOAD, key: &key, before, after: after.as_ref() };
        let installation = installed.map(|item| Delta { kind: &item.kind, key: &item.key, before: None, after: Some(&item.value) });
        with_installation(terminal, installation, metadata::prepare_batch)
    }

    // 安装与历史在同一份已提交快照内回读，不能用待提交的载荷作为确认凭据。
    fn read_actual(&self, db: &Database, installed: Option<&Item>) -> io::Result<(Option<Value>, Option<Value>)> {
        let conn = db.read_connection().map_err(io::Error::other)?;
        let tx = conn.unchecked_transaction().map_err(io::Error::other)?;
        let history = self.history(&tx, self.pending.is_some())?;
        let value = installed.map(|item| installation_recovery::publication_value(&tx, item)).transpose()?.flatten();
        let committed = tx.commit();
        committed.map(|()| (history, value)).map_err(io::Error::other)
    }

    fn finish(&self, db: &Database, staged: Staged) -> io::Result<()> {
        // 没有待确认收据就不打开新的事务；重复结算不应推进历史代次。
        if staged.change.is_none() {
            return Ok(());
        }
        let installed = staged.installed.as_ref();
        let (history, value) = self.read_actual(db, installed).map_err(metadata::unprotected)?;
        let key = self.id.to_string();
        let terminal = (archive::DOWNLOAD, key.as_str(), history.as_ref());
        let installation = installed.map(|item| (item.kind.as_str(), item.key.as_str(), value.as_ref()));
        with_installation(terminal, installation, |actuals| metadata::finish_batch(staged.change, actuals))
    }
}

// 两端均以终态在前，相关登记在后组成一批；不会分两次认可同一发布。
fn with_installation<T, R>(terminal: T, installation: Option<T>, use_batch: impl FnOnce(&[T]) -> R) -> R {
    match installation {
        Some(item) => use_batch(&[terminal, item]),
        None => use_batch(&[terminal]),
    }
}
