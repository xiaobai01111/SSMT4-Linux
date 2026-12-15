//! 展示的是最近一次回读和结算的凭据，不重新执行恢复，也不读取选择的内容对象。
use super::{
    Source, Step, browser, configuration, invalid, is_retired_kind, pending, portable, rebuild_id, resources, save, scan, sql, state,
};
use crate::server::metadata::rebuild_receipt::display_time;
use crate::{UiIssue, server::filesystem::ensure_writable_mount};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, fs::File, io};

const LAST: &str = "settledPlan";
const BLOCKER: &str = "planBlocker";

// 分类只说明已经定位的只读目标，不替代实际发布或同步的诊断。
#[derive(Clone, Copy, Debug, Deserialize, Serialize, thiserror::Error)]
pub(in crate::server::metadata) enum ReadOnly {
    #[error("配置目录以只读方式挂载")]
    #[serde(rename = "dataRecovery.reason.configReadOnly")]
    Config,
    #[error("游戏配置目录以只读方式挂载")]
    #[serde(rename = "dataRecovery.reason.gameConfigReadOnly")]
    GameConfig,
    #[error("所选恢复目标以只读方式挂载")]
    #[serde(rename = "dataRecovery.reason.targetReadOnly")]
    Target,
}

impl ReadOnly {
    pub(in crate::server::metadata) fn check(self, dir: &File) -> io::Result<()> {
        ensure_writable_mount(dir).map_err(|error| self.classify(error))
    }

    // 仅在已定位的目标写入失败时调用，不能用来解释回读、目录身份或发布后的同步错误。
    pub(in crate::server::metadata) fn classify(self, error: io::Error) -> io::Error {
        if error.kind() == io::ErrorKind::ReadOnlyFilesystem && Self::from_io(&error).is_none() {
            io::Error::new(error.kind(), self)
        } else {
            error
        }
    }

    pub(super) fn from_io(error: &io::Error) -> Option<Self> {
        error
            .get_ref()?
            .downcast_ref::<Self>()
            .copied()
            .or_else(|| UiIssue::from_io(error).filter(|issue| issue.code == "RECOVERY_TARGET_READ_ONLY").map(|_| Self::Target))
    }
}

// 阻塞原因附在仍待执行的计划上，但不是发布凭据。
#[derive(Deserialize, Serialize)]
enum Blocker {
    #[serde(rename = "dataRecovery.reason.targetSpaceInsufficient")]
    Space,
    #[serde(rename = "dataRecovery.reason.browserProfileCompensation")]
    BrowserProfileCompensation,
    #[serde(untagged)]
    Mount(ReadOnly),
}

// 「结算中」表示逐项已回读，尚未提交可信头事务。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Phase {
    Queued,
    Publishing,
    Settling,
    Settled,
}

// 已回读不保证私有字段被还原；也不从回执载入原始配置。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Readback {
    // 展示使用稳定业务键，不写临时对象路径。
    kind: String,
    key: String,
    verified: bool,
    // 只记录是否有待配置角色，不揭露任何私有字段值。
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    private_fields_unverified: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    source: Option<&'static str>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::server::metadata) struct Progress {
    // 重建有自己独立的回执，展示阶段不混入普通步骤。
    scope: &'static str,
    phase: Phase,
    items: Vec<Readback>,
    #[serde(skip_serializing_if = "Option::is_none")]
    blocker: Option<Blocker>,
    // 只有最终回执自带结算时间；待办进度不伪造完成时间。
    #[serde(skip_serializing_if = "Option::is_none")]
    settled_at: Option<u64>,
}

impl Progress {
    pub(in crate::server::metadata) fn pending(&self) -> bool {
        !matches!(self.phase, Phase::Settled)
    }
}

// 与可信头和步骤删除在同一事务内提交。至多一份，仅保留业务标识，不含路径见证或配置值。
// 正常处理旧回执时保留原有项目顺序与可移植来源标记。
#[derive(Serialize, Deserialize)]
struct Receipt<K: Ord> {
    at: u64,
    items: Vec<(K, K)>,
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    unverified_games: BTreeSet<K>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    portable: bool,
}

// 此处记录最终状态时，调用方已经重新核对全批，并持有写事务。
pub(super) fn settle(tx: &Connection, batch: &[Step], at: u64) -> io::Result<()> {
    let items = batch.iter().map(|s| (s.item.kind.as_str(), s.item.key.as_str())).collect();
    let unverified_games = batch
        .iter()
        .filter(|s| s.before.config_stage.as_ref().is_some_and(|ticket| ticket.private_fields_unverified()))
        .map(|s| s.item.key.as_str())
        .collect();
    let portable = batch.iter().any(|s| s.before.portable().is_some());
    save(tx, LAST, Receipt { at, items, unverified_games, portable })
}

// 新选择创建时清理上一轮回执，避免取消后显示与该选择无关的结算。
pub(super) fn clear(tx: &Connection) -> io::Result<()> {
    let removed = tx.execute("DELETE FROM state WHERE name IN (?,?)", [LAST, BLOCKER]);
    removed.map(drop).map_err(sql)
}

// 阻塞提示可独立更新；不能因此清除已经提交的回执。
pub(in crate::server::metadata) fn clear_blocker(db: &Connection) -> io::Result<()> {
    db.execute("DELETE FROM state WHERE name=?", [BLOCKER]).map(drop).map_err(sql)
}

pub(super) fn record_failure(db: &Connection, error: &io::Error) -> io::Result<()> {
    // 只缓存能够指导续作的诊断，新的未分类错误不沿用上次只读提示。
    let blocker = match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => Some(Blocker::Space),
        _ => ReadOnly::from_io(error).map(Blocker::Mount),
    };
    if let Some(blocker) = blocker { save(db, BLOCKER, blocker) } else { clear_blocker(db) }
}

pub(in crate::server::metadata) fn progress(db: &Connection) -> io::Result<Option<Progress>> {
    // 同一次只读事务内取阶段和逐项结果，不能把上一批的 done 配到下一批的选择。
    let tx = db.unchecked_transaction().map_err(sql)?;
    let publishing = state::<bool>(&tx, "publishing")?.unwrap_or(false);
    let phase = if publishing { Phase::Publishing } else { Phase::Queued };
    if let Some(scope) = rebuild_scope(&tx)? {
        let blocker = rebuild_blocker(&tx, scope)?;
        return Ok(Some(Progress { scope, phase, items: Vec::new(), blocker, settled_at: None }));
    }
    item_progress(&tx, phase, publishing)
}

fn item_progress(db: &Connection, phase: Phase, publishing: bool) -> io::Result<Option<Progress>> {
    let items = pending_items(db, publishing)?;
    if !items.is_empty() {
        let phase = if publishing && items.iter().all(|item| item.verified) { Phase::Settling } else { phase };
        let blocker = state(db, BLOCKER)?;
        return Ok(Some(Progress { scope: "items", phase, items, blocker, settled_at: None }));
    }
    if publishing {
        return Err(invalid("恢复计划已开始发布，但缺少已确认的项目"));
    }
    settled(db)
}

fn settled(db: &Connection) -> io::Result<Option<Progress>> {
    // 没有待办时仅用最终回执；不重新读取源来重写已结算的确认。
    let Some(receipt) = state::<Receipt<String>>(db, LAST)? else { return Ok(None) };
    if receipt.items.is_empty() {
        return Err(invalid("恢复结算回执缺少项目"));
    }
    Ok(Some(Progress {
        scope: "items",
        phase: Phase::Settled,
        items: receipt
            .items
            .into_iter()
            .map(|(kind, key)| {
                let private_fields_unverified = kind == configuration::GAME && receipt.unverified_games.contains(&key);
                let source = portable_source(&kind, &key, receipt.portable);
                Readback { kind, key, verified: true, private_fields_unverified, source }
            })
            .collect(),
        blocker: None,
        settled_at: Some(display_time(receipt.at)?),
    }))
}

fn rebuild_scope(db: &Connection) -> io::Result<Option<&'static str>> {
    // 整档案与整库重建不能拿普通步骤的 done 推算；先看独立档案计划。
    if state::<browser::ProfilePlan>(db, browser::PROFILE_PLAN)?.is_some() {
        return Ok(Some("browser"));
    }
    if rebuild_id(db)?.is_some() && pending(db)? {
        return Ok(Some("database"));
    }
    Ok(None)
}

fn rebuild_blocker(db: &Connection, scope: &str) -> io::Result<Option<Blocker>> {
    // 档案转移补偿优先于上一次的只读或空间诊断。
    if scope == "browser" && browser::compensation_root(db)?.is_some() {
        return Ok(Some(Blocker::BrowserProfileCompensation));
    }
    state(db, BLOCKER)
}

fn pending_items(db: &Connection, publishing: bool) -> io::Result<Vec<Readback>> {
    // 顺序来自确认清单；退役步骤不计入整批的结算状态。
    let mut stmt = db.prepare("SELECT kind,key,done,source,id,action FROM steps ORDER BY ordinal").map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    let mut items = Vec::new();
    while let Some(row) = rows.next().map_err(sql)? {
        let kind = row.get_ref(0).map_err(sql)?.as_str().map_err(io::Error::other)?;
        if !is_retired_kind(kind) {
            items.push(Readback::from_row(row, kind, publishing)?);
        }
    }
    Ok(items)
}

fn portable_source(kind: &str, key: &str, portable: bool) -> Option<&'static str> {
    // 只有全局首页设置来自可移植包，其他项目不能沿用整批的来源标记。
    (kind == configuration::HOME && key == configuration::HOME_KEY && portable).then_some(portable::SOURCE)
}

impl Readback {
    fn from_row(row: &rusqlite::Row<'_>, kind: &str, publishing: bool) -> io::Result<Self> {
        let verified = verified(row, kind, publishing)?;
        let private_fields_unverified = verified && kind == configuration::GAME && private_fields_unverified(row)?;
        let key: String = row.get(1).map_err(sql)?;
        let id: String = row.get(4).map_err(sql)?;
        // 来源只显示宿主为可移植设置构造的 ID，不渲染凭据本身。
        let from_package = kind == configuration::HOME && id == scan::id(kind, &key, portable::SOURCE);
        let source = portable_source(kind, &key, from_package);
        Ok(Self { kind: kind.into(), key, verified, private_fields_unverified, source })
    }
}

fn verified(row: &rusqlite::Row<'_>, kind: &str, publishing: bool) -> io::Result<bool> {
    // 只有已进入发布状态才允许 done；未知状态仍是索引错误。
    let verified = match row.get::<_, i64>(2).map_err(sql)? {
        0 => false,
        1 if publishing => true,
        _ => return Err(invalid("恢复计划的回读记录与发布状态不一致")),
    };
    if verified && restores_resources(row, kind)? {
        // 旧版无资源暂存凭据的 done 不能报告为已核验。
        return Ok(row_source(row)?.is_some_and(|source| source.resource_stage.is_some()));
    }
    Ok(verified)
}

fn restores_resources(row: &rusqlite::Row<'_>, kind: &str) -> io::Result<bool> {
    let restoring = resources::is_kind(kind) && row.get_ref(5).map_err(sql)?.as_str().map_err(io::Error::other)? == "restore";
    Ok(restoring)
}

fn private_fields_unverified(row: &rusqlite::Row<'_>) -> io::Result<bool> {
    // 只有已回读的游戏配置才报告公开字段恢复后的剩余角色。
    let ticket = row_source(row)?.and_then(|source| source.config_stage);
    Ok(ticket.is_some_and(|ticket| ticket.private_fields_unverified()))
}

fn row_source(row: &rusqlite::Row<'_>) -> io::Result<Option<Source>> {
    let encoded: Option<String> = row.get(3).map_err(sql)?;
    // 无法解析的旧前态不给展示添加保证；索引列的读取错误照常返回。
    Ok(encoded.as_deref().and_then(|source| Source::from_json(source).ok()))
}

#[cfg(test)]
#[test]
fn pending_mount_blocker_survives_reopen_without_rewriting_progress() -> io::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let open = || Connection::open(file.path()).map_err(sql);
    let db = open()?;
    db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
    let inserted = db.execute(
        "INSERT INTO steps (id,kind,key,action,done) VALUES ('first','config-game','alpha','restore',1),('next','config-game','beta','restore',0)",
        [],
    );
    inserted.map_err(sql)?;
    save(&db, "publishing", true)?;

    let read_only = || io::Error::from_raw_os_error(libc::EROFS);
    record_failure(&db, &ReadOnly::GameConfig.classify(read_only()))?;
    drop(db);

    let db = open()?;
    let display = || serde_json::to_value(progress(&db)?).map_err(io::Error::from);
    let report = display()?;
    assert_eq!(report["phase"], "publishing");
    assert_eq!(report["blocker"], "dataRecovery.reason.gameConfigReadOnly");
    assert_eq!(report["items"][0]["verified"], true);
    assert_eq!(report["items"][1]["verified"], false);

    // 发布后同步等窗口的裸错误不代表某个已定位挂载点以只读方式挂载。
    record_failure(&db, &read_only())?;
    let mut expected = report;
    expected.as_object_mut().expect("progress object").retain(|field, _| field != "blocker");
    assert_eq!(display()?, expected);

    record_failure(&db, &ReadOnly::Config.classify(read_only()))?;
    record_failure(&db, &ReadOnly::Config.classify(io::Error::from_raw_os_error(libc::EACCES)))?;
    assert_eq!(display()?, expected);
    Ok(())
}

#[cfg(test)]
#[test]
fn quota_error_keeps_the_queued_plan_and_a_distinct_storage_reason() -> io::Result<()> {
    // 写入受空间阻塞不推进待办的发布阶段。
    let db = Connection::open_in_memory().map_err(sql)?;
    db.execute_batch(include_str!("../index.sql")).map_err(sql)?;
    let inserted = db.execute("INSERT INTO steps (id,kind,key,action,done) VALUES ('game','config-game','demo','restore',0)", []);
    inserted.map_err(sql)?;
    record_failure(&db, &io::Error::from_raw_os_error(libc::EDQUOT))?;
    let report = serde_json::to_value(progress(&db)?)?;
    assert_eq!(report["phase"], "queued");
    assert_eq!(report["blocker"], "dataRecovery.reason.targetSpaceInsufficient");
    assert_eq!(report["items"][0]["verified"], false);
    Ok(())
}
