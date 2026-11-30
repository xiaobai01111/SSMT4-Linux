//! 在线观测只引用独立索引中的对象，业务回执仍由各自的保存协议结算。
//! 快照状态和角色摘要在同一事务中发布；其他读取者不能看到半份观测。
//! 关闭状态禁止后续单角色变更，但保留给关闭扫描读取。
use super::{
    identity::{Endpoint, Live},
    payload::{Records, blocked},
    unavailable,
};
use crate::server::metadata::{fixed::Store, objects, scan, sql};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io,
};

// 来源目录与观测索引分开：已登记但无法读取的来源仍需报告。
const ORIGINS: &str = "browserOrigins";

pub(super) fn origins(store: &Store) -> io::Result<BTreeSet<String>> {
    scan::state(&store.db, ORIGINS).map(Option::unwrap_or_default)
}

pub(super) fn save_origins(store: &Store, origins: BTreeSet<String>) -> io::Result<()> {
    scan::save(&store.db, ORIGINS, origins)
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

fn observation_key(endpoint: Endpoint<'_>) -> String {
    format!("browser-observation-{}", endpoint.origin.digest)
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
    let observation = scan::state::<Observation>(&tx, &observation_key(endpoint))?;
    let Some(observation) = observation.filter(|seen| seen.matches(endpoint, id.as_deref(), closing)) else {
        return Ok(None);
    };
    let query = ObservationRows { db: &tx, objects: &store.objects, origin: endpoint.origin.address };
    let records = Records { records: query.read_values()?, unreadable: observation.unreadable, credentials: observation.credentials };
    records.validate()?;
    Ok(Some(records))
}

// 正常启动/复查允许活动读数；提交关闭报告必须看到同一会话的封存值。
impl Observation {
    fn matches(&self, endpoint: Endpoint<'_>, id: Option<&str>, closing: Option<&str>) -> bool {
        let for_phase = closing.is_none_or(|id| id == self.session && self.closed);
        self.profile == endpoint.profile.identity && id == Some(self.session.as_str()) && for_phase
    }
}

/// 可写性是观测的属性，不等价于档案路径存在或角色名合法。
pub(super) fn can_write(db: &Connection, live: Live<'_>, role: &str) -> io::Result<bool> {
    let observation = scan::state::<Observation>(db, &observation_key(live.endpoint))?;
    Ok(observation.is_some_and(|obs| obs.matches(live.endpoint, Some(live.id), None) && !obs.closed && !blocked(&obs.unreadable, role)))
}

/// 先验证/保存内容，再提交索引引用。锁仍在时只回收不再被索引或可信历史引用的对象。
fn update(store: &mut Store, origin: &str, write: impl FnOnce(&ObservationRows<'_>) -> io::Result<BTreeSet<String>>) -> io::Result<()> {
    store.with_objects(|store| update_locked(store, origin, write))
}

// 尽早取得事务写权限，避免在需要发布对象后才发现 SQLite 写锁争用。
fn update_locked(
    store: &mut Store,
    origin: &str,
    write: impl FnOnce(&ObservationRows<'_>) -> io::Result<BTreeSet<String>>,
) -> io::Result<()> {
    let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let rows = ObservationRows { db: &tx, objects: &store.objects, origin };
    let replaced = write(&rows)?;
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
    let endpoint = current.live.endpoint;
    update(store, endpoint.origin.address, |rows| rows.replace_all(current))
}

/// 单角色更新只能随其已确认业务回执发布；缺值代表已确认删除。
pub(super) struct RecordUpdate<'a> {
    pub live: Live<'a>,
    pub role: &'a str,
    pub value: Option<&'a Value>,
}

pub(super) fn save_record(store: &mut Store, edit: RecordUpdate<'_>) -> io::Result<()> {
    update(store, edit.live.endpoint.origin.address, |rows| rows.replace_record(edit))
}

// 固定既有索引协议：每个来源/角色只引用一个已经按摘要校验的内容对象。
struct ObservationRows<'a> {
    db: &'a Connection,
    objects: &'a File,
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
            let value = objects::value(self.objects, &digest)?;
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
        scan::save(self.db, &observation_key(current.live.endpoint), observation)?;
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
