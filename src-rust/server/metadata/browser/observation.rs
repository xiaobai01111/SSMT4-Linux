//! 在线观测只引用独立索引中的对象，业务回执仍由各自的保存协议结算。
//! 快照状态和角色摘要在同一事务中发布；其他读取者不能看到半份观测。
//! 关闭状态禁止后续单角色变更，但保留给关闭扫描读取。
use super::{
    identity::{Endpoint, Live, Origin},
    payload::{Records, blocked},
    unavailable,
};
use crate::server::metadata::{fixed::Store, objects, scan, sql, witness::ObjectDirectory};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

// 来源目录与观测索引分开：已登记但无法读取的来源仍需报告。
const ORIGINS: &str = "browserOrigins";
const SOURCE_RECHECKS: &str = "browserSourceRechecks";

pub(super) fn origins(db: &Connection) -> io::Result<BTreeSet<String>> {
    scan::state(db, ORIGINS).map(Option::unwrap_or_default)
}

pub(super) fn save_origins(db: &Connection, origins: BTreeSet<String>) -> io::Result<()> {
    scan::save(db, ORIGINS, origins)
}

pub(super) fn rechecks(db: &Connection) -> io::Result<BTreeSet<String>> {
    scan::state(db, SOURCE_RECHECKS).map(Option::unwrap_or_default)
}

// 标记要求下一轮重新读取，而不是授予使用上一轮读数的权限。
pub(super) fn recheck(db: &Connection, address: &str, required: bool) -> io::Result<()> {
    let mut sources = rechecks(db)?;
    let changed = if required { sources.insert(address.into()) } else { sources.remove(address) };
    if changed {
        scan::save(db, SOURCE_RECHECKS, sources)?;
    }
    Ok(())
}

// 使用既有序列化字段，恢复库升级时不能把未识别的状态解释为有效观测。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Observation {
    session: String,
    profile: String,
    closed: bool,
    unreadable: BTreeSet<String>,
    credentials: BTreeSet<String>,
}

fn observation_key(origin: &Origin<'_>) -> String {
    format!("browser-observation-{}", origin.digest)
}

// 只展示未归档凭据的存在，不使用历史观测授权重放任何值。
pub(super) fn credential_warning(db: &Connection, origin: &Origin<'_>, profile: &str) -> io::Result<Option<(&'static str, bool)>> {
    let raw = db
        .query_row("SELECT value FROM state WHERE name=?", [observation_key(origin)], |r| r.get::<_, String>(0))
        .optional()
        .map_err(sql)?;
    let Some(raw) = raw else { return Ok(None) };
    Ok(match serde_json::from_str::<Observation>(&raw) {
        Ok(seen) if seen.profile == profile && seen.credentials.contains("bookmarks") => {
            Some(("原档案中的书签凭据未归档，需重新配置", true))
        }
        Ok(_) => None,
        Err(_) => Some(("上次观测的凭据状态无法核对", false)),
    })
}

/// 读事务与对象共享锁一起固定摘要和对象的代次，不能在回收后再打开原摘要。
pub(super) fn load(store: &Store, endpoint: Endpoint<'_>, closing: Option<&str>) -> io::Result<Option<Records>> {
    store.objects.lock_shared()?;
    let result = read_locked(store, endpoint, closing);
    store.objects.unlock()?;
    result
}

// 会话和身份先从固定事务核对，确认后才读取可能较大的对象。
fn read_locked(store: &Store, endpoint: Endpoint<'_>, closing: Option<&str>) -> io::Result<Option<Records>> {
    let tx = store.db.unchecked_transaction().map_err(sql)?;
    let id = scan::state::<String>(&tx, "sessionId")?;
    let observation = scan::state::<Observation>(&tx, &observation_key(endpoint.origin))?;
    let Some(observation) = observation.filter(|seen| seen.matches(endpoint, id.as_deref(), closing)) else {
        return Ok(None);
    };
    let query = ObservationRows { db: &tx, objects: &store.objects, origin: endpoint.origin.address };
    let records = Records { records: query.read_values()?, unreadable: observation.unreadable, credentials: observation.credentials };
    records.validate()?;
    endpoint.profile.verify_handoff()?;
    Ok(Some(records))
}

// 正常启动/复查允许活动读数；提交关闭报告必须看到同一会话的封存值。
impl Observation {
    fn matches(&self, endpoint: Endpoint<'_>, id: Option<&str>, closing: Option<&str>) -> bool {
        let for_phase = closing.is_none_or(|id| id == self.session && self.closed);
        self.profile == endpoint.profile.identity && id == Some(self.session.as_str()) && for_phase
    }
}

pub(super) enum SourceStatus {
    Unobserved,
    Partial,
    Ineligible,
}

pub(super) fn source_status(db: &Connection, live: Live<'_>) -> io::Result<SourceStatus> {
    let seen = scan::state::<Observation>(db, &observation_key(live.endpoint.origin))?;
    let Some(seen) = seen.filter(|seen| seen.matches(live.endpoint, Some(live.id), None)) else {
        return Ok(SourceStatus::Unobserved);
    };
    Ok(if !seen.closed && !seen.unreadable.is_empty() { SourceStatus::Partial } else { SourceStatus::Ineligible })
}

/// 可写性是观测的属性，不等价于档案路径存在或角色名合法。
pub(super) fn can_write(db: &Connection, live: Live<'_>, role: &str) -> io::Result<bool> {
    let observation = scan::state::<Observation>(db, &observation_key(live.endpoint.origin))?;
    Ok(observation.is_some_and(|obs| obs.matches(live.endpoint, Some(live.id), None) && !obs.closed && !blocked(&obs.unreadable, role)))
}

/// 先验证/保存内容，再提交索引引用。锁仍在时只回收不再被索引或可信历史引用的对象。
fn update(store: &mut Store, live: Live<'_>, write: impl FnOnce(&ObservationRows<'_>) -> io::Result<BTreeSet<String>>) -> io::Result<()> {
    store.with_objects(|store| update_locked(store, live, write))
}

// 尽早取得事务写权限，避免在需要发布对象后才发现 SQLite 写锁争用。
fn update_locked(
    store: &mut Store,
    live: Live<'_>,
    write: impl FnOnce(&ObservationRows<'_>) -> io::Result<BTreeSet<String>>,
) -> io::Result<()> {
    let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let rows = ObservationRows { db: &tx, objects: &store.objects, origin: live.endpoint.origin.address };
    let replaced = write(&rows)?;
    live.endpoint.profile.verify_handoff()?;
    let () = tx.commit().map_err(sql)?;
    for digest in replaced {
        objects::release(store, &digest)?;
    }
    Ok(())
}

/// 本轮完整观测替换该来源的旧视图；不会改其他来源。
pub(super) struct Current<'a> {
    pub live: Live<'a>,
    pub closed: bool,
    pub records: Records,
}

pub(super) fn save(store: &mut Store, current: Current<'_>) -> io::Result<()> {
    update(store, current.live, |rows| rows.replace_all(current))
}

/// 重置时不替换已有观测，但仍须按同一来源写入诊断与重查标记。
pub(super) struct SourceUpdate<'a> {
    pub live: Live<'a>,
    pub records: Option<Records>,
}

// 现场读数与展示报告一起发布。使用同一事务再次校验会话和旧报告。
pub(super) fn save_source(
    store: &mut Store,
    source: SourceUpdate<'_>,
    stage: impl FnOnce(&Connection, &ObjectDirectory) -> io::Result<()>,
) -> io::Result<()> {
    let SourceUpdate { live, records } = source;
    update(store, live, |rows| {
        stage(rows.db, rows.objects)?;
        records.map_or_else(|| Ok(BTreeSet::new()), |records| rows.replace_all(Current { live, closed: false, records }))
    })
}

/// 单角色更新只能随其已确认业务回执发布；缺值代表已确认删除。
pub(super) struct RecordUpdate<'a> {
    pub live: Live<'a>,
    pub role: &'a str,
    pub value: Option<&'a Value>,
}

pub(super) fn save_record(store: &mut Store, edit: RecordUpdate<'_>) -> io::Result<()> {
    update(store, edit.live, |rows| rows.replace_record(edit))
}

// 固定既有索引协议：每个来源/角色只引用一个已经按摘要校验的内容对象。
struct ObservationRows<'a> {
    db: &'a Connection,
    objects: &'a ObjectDirectory,
    origin: &'a str,
}

impl ObservationRows<'_> {
    // 每个摘要在使用前重新校验，不能把对象损坏当作现场值。
    fn read_values(&self) -> io::Result<BTreeMap<String, Value>> {
        let mut stmt = self.db.prepare("SELECT role,digest FROM browser_observations WHERE origin=?").map_err(sql)?;
        let mut rows = stmt.query([self.origin]).map_err(sql)?;
        let mut records = BTreeMap::new();
        while let Some(row) = rows.next().map_err(sql)? {
            let role: String = row.get(0).map_err(sql)?;
            let digest: String = row.get(1).map_err(sql)?;
            let value = objects::value(self.db, self.objects, &digest)?;
            records.insert(role, value);
        }
        Ok(records)
    }

    // 同一对象可能供多个角色引用，此处只跟踪唯一的旧摘要。
    fn old_digests(&self) -> io::Result<BTreeSet<String>> {
        let mut stmt = self.db.prepare("SELECT DISTINCT digest FROM browser_observations WHERE origin=?").map_err(sql)?;
        let rows = stmt.query_map([self.origin], selected_digest).map_err(sql)?;
        rows.collect::<rusqlite::Result<_>>().map_err(sql)
    }

    // 来源内已移除的角色通过替换整组索引删除，不留下上一轮可见值。
    fn replace_all(&self, current: Current<'_>) -> io::Result<BTreeSet<String>> {
        let mut replaced = self.old_digests()?;
        let _removed_rows = self.db.execute("DELETE FROM browser_observations WHERE origin=?", [self.origin]).map_err(sql)?;
        for (role, value) in current.records.records {
            let digest = objects::store_document(self.db, self.objects, &value)?;
            self.set_digest(&role, Some(&digest))?;
            drop(replaced.take(&digest));
        }
        let observation = Observation {
            session: current.live.id.into(),
            profile: current.live.endpoint.profile.identity.clone(),
            closed: current.closed,
            unreadable: current.records.unreadable,
            credentials: current.records.credentials,
        };
        scan::save(self.db, &observation_key(current.live.endpoint.origin), observation)?;
        Ok(replaced)
    }

    fn digest(&self, role: &str) -> io::Result<Option<String>> {
        self.db
            .query_row("SELECT digest FROM browser_observations WHERE origin=? AND role=?", params![self.origin, role], selected_digest)
            .optional()
            .map_err(sql)
    }

    /// 已确认保存只替换这个角色。再次检查关闭状态，避免迟到回执覆盖最后观测。
    fn replace_record(&self, edit: RecordUpdate<'_>) -> io::Result<BTreeSet<String>> {
        if !can_write(self.db, edit.live, edit.role)? {
            return Err(unavailable());
        }
        let old = self.digest(edit.role)?;
        let digest = edit.value.map(|value| objects::store_document(self.db, self.objects, value)).transpose()?;
        if old == digest {
            return Ok(BTreeSet::new());
        }
        self.set_digest(edit.role, digest.as_deref())?;
        Ok(old.into_iter().collect())
    }

    // 这里的删除只撤销观测引用，可信头和历史引用仍由各自事务管理。
    fn set_digest(&self, role: &str, digest: Option<&str>) -> io::Result<()> {
        let changed = match digest {
            Some(digest) => self.db.execute(
                "INSERT INTO browser_observations(origin,role,digest) VALUES(?,?,?) ON CONFLICT(origin,role) DO UPDATE SET digest=excluded.digest",
                params![self.origin, role, digest],
            ),
            None => self.db.execute(
                "DELETE FROM browser_observations WHERE origin=? AND role=?",
                params![self.origin, role],
            ),
        };
        changed.map(drop).map_err(sql)
    }
}

fn selected_digest(row: &rusqlite::Row<'_>) -> rusqlite::Result<String> {
    let digest = row.get(0)?;
    Ok(digest)
}
