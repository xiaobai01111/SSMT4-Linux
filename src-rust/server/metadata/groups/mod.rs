//! 一次源事务只对应一个凭据组。任一键处于第三种状态，都不能部分认可其余键。
use super::{
    Snapshot, browser, business_db, configuration,
    fixed::Store,
    game_files, installs, invalid, objects, package_issue,
    receipts::{head, point, unprotected},
    resources,
    scan::{self, equivalent},
    sql,
    witness::ObjectDirectory,
};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde_json::Value;
use std::{collections::BTreeSet, io};

mod prepare;
mod report;
pub(crate) use prepare::{prepare_batch, prepare_deletion};
pub(in crate::server::metadata) use report::receipt_groups;
pub(super) use report::{AWAITING_CHECK, CONFLICT, Member, UNAVAILABLE, receipt_members};

// 数据库替换续作可暂时看不到活动库，仍须证明已选择的那些凭据未损坏。
pub(super) fn verify_receipts<'a>(store: &Store, keys: impl IntoIterator<Item = (&'a str, &'a str)>) -> io::Result<()> {
    let db = &store.db;
    let evidence = Evidence { db, dir: &store.objects };
    let mut lookup = db.prepare("SELECT id FROM receipts WHERE kind=? AND key=?").map_err(sql)?;
    let mut checked = BTreeSet::new();
    // 计划可选择同一组的多个键；每组完整验证一次，不能按已选子集核对。
    for (kind, key) in keys {
        let Some(id): Option<String> = lookup.query_row([kind, key], |row| row.get(0)).optional().map_err(sql)? else { continue };
        if checked.contains(&id) {
            continue;
        }
        let group = Group::load(db, &id)?;
        evidence.verify_group(&group)?;
        checked.insert(id);
    }
    Ok(())
}

/// 本次业务提交的成员；None 表示明确删除，不代表读取失败。
pub(crate) struct Delta<'a> {
    pub kind: &'a str,
    pub key: &'a str,
    pub before: Option<&'a Value>,
    pub after: Option<&'a Value>,
}

// 契约在原业务提交之后调用；快照不能用显示层过滤后的数据代替。
/// 回读只包含已成功读取的键。未返回的成员不能当作删除。
pub(crate) type Actual<'a> = (&'a str, &'a str, Option<&'a Value>);

// SQLite 的 NULL 对应删除。选用摘要而不是现场对象作为索引事务输入。
#[derive(serde::Serialize)]
struct Record {
    kind: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
}

impl Record {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<Self>> {
        let kind: String = row.get(0)?;
        if super::is_retired_kind(&kind) {
            return Ok(None);
        }
        let key = row.get(1)?;
        let before = row.get(2)?;
        let after = row.get(3)?;
        Ok(Some(Self { kind, key, before, after }))
    }

    fn key(&self) -> (&str, &str) {
        (&self.kind, &self.key)
    }
}

// rowid 是写入凭据时保留的源事务成员顺序，结算历史也沿用此顺序。
struct Group<'a> {
    id: &'a str,
    records: Vec<Record>,
}
impl<'a> Group<'a> {
    fn load(db: &Connection, id: &'a str) -> io::Result<Self> {
        let mut stmt = db.prepare("SELECT kind,key,before,after FROM receipts WHERE id=? ORDER BY rowid").map_err(sql)?;
        let mut rows = stmt.query_map([id], Record::from_row).map_err(sql)?.peekable();
        // peek 区分不存在与只包含退役成员：后者仍保留源事务顺序和身份。
        if rows.peek().is_none() {
            return Err(invalid("待确认凭据不存在"));
        }
        let records = rows.filter_map(Result::transpose).collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
        Ok(Self { id, records })
    }

    fn consume(&self, db: &Connection) -> io::Result<()> {
        let mut delete = db.prepare("DELETE FROM receipts WHERE id=? AND kind=? AND key=?").map_err(sql)?;
        // 旧安装事务可能同时带下载历史；仅结算核对过的成员，保留退役键原来的证据。
        self.records.iter().try_for_each(|r| {
            let removed = delete.execute([self.id, &r.kind, &r.key]).map_err(sql)?;
            if removed == 1 { Ok(()) } else { Err(invalid("待结算的业务回执已改变")) }
        })
    }

    fn planned(&self, db: &Connection) -> io::Result<bool> {
        let mut stmt = db.prepare("SELECT EXISTS(SELECT 1 FROM steps WHERE kind=? AND key=?)").map_err(sql)?;
        // 已排队和已回读的步骤都占有此键，直至最终结算释放整组。
        for r in &self.records {
            let planned: bool = stmt.query_row([&r.kind, &r.key], crate::server::database::first_column).map_err(sql)?;
            if planned {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn includes_layout(&self) -> bool {
        self.records.iter().any(|record| record.key() == ("layout", "active"))
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Readings {
    After,
    Before,
    Conflict,
    Unavailable,
}

#[derive(Clone, Copy)]
struct Evidence<'a> {
    db: &'a Connection,
    dir: &'a ObjectDirectory,
}

impl Evidence<'_> {
    fn checked_head(&self, (kind, key): (&str, &str)) -> io::Result<Option<String>> {
        let row = self.db.query_row("SELECT current,format,generation FROM heads WHERE kind=? AND key=?", [kind, key], |r| {
            let current = r.get(0)?;
            let format = r.get::<_, i64>(1)?;
            let generation = r.get::<_, i64>(2)?;
            Ok((current, format, generation))
        });
        match row.optional().map_err(sql)? {
            Some((_, format, generation)) if format != 1 || generation < 1 => Err(invalid("可信头的版本或代次无效")),
            Some((digest, _, _)) => Ok(digest),
            None => Ok(None),
        }
    }

    fn verify_group(&self, group: &Group<'_>) -> io::Result<()> {
        // 最后确认的头和两侧保全对象都必须可用，才能把回执交给续作。
        for record in &group.records {
            self.confirm_head(record)?;
            for digest in record.before.iter().chain(record.after.iter()) {
                objects::complete(self.db, self.dir, digest)?;
            }
        }
        Ok(())
    }

    // 有些角色保存后才分配；读取失败不是“值不同”，也不能确认一笔业务提交。
    fn same(&self, key: (&str, &str), id: Option<&str>, value: Option<&Value>) -> io::Result<bool> {
        let old = id.map(|d| objects::complete(self.db, self.dir, d)).transpose()?;
        let actual = installs::observed_value(key, value, old.as_ref());
        Ok(scan::equivalent_for(key, (actual, old.as_ref())))
    }

    // 先复核可信头，即使这轮没有拿到回读也不能悄悄忽略已经过期的成员。
    fn confirm_head(&self, record: &Record) -> io::Result<()> {
        if self.checked_head(record.key())? != record.before {
            return Err(invalid("业务事务的可信头已改变"));
        }
        Ok(())
    }

    fn compare(&self, record: &Record, actual: Option<&Value>) -> io::Result<(bool, bool)> {
        let key = record.key();
        let saved = record.before.as_deref().map(|digest| objects::complete(self.db, self.dir, digest)).transpose()?;
        if let Some(reason) = package_issue::descriptor_missing(key.0, actual, saved.as_ref()) {
            return Err(invalid(reason));
        }
        let before = scan::equivalent_for(key, (installs::observed_value(key, actual, saved.as_ref()), saved.as_ref()));
        let after = self.same(key, record.after.as_deref(), actual)?;
        Ok((before, after))
    }
}

// 对账与显示共享整组读数；只有中断核对可在读回前态时撤回准备记录。
fn readings(evidence: Evidence<'_>, group: &Group<'_>, source: Readback<'_>) -> io::Result<Readings> {
    let (mut before, mut after) = (true, true);
    for record in &group.records {
        evidence.confirm_head(record)?;
        let Some(actual) = source.lookup(group, record) else {
            return Ok(Readings::Unavailable);
        };
        let (matches_before, matches_after) = evidence.compare(record, actual)?;
        before &= matches_before;
        after &= matches_after;
        // 同组一部分等于前态、另一部分等于后态时，不能拆成两笔提交。
    }
    Ok(match (before, after) {
        (_, true) => Readings::After,
        (true, false) => Readings::Before,
        _ => Readings::Conflict,
    })
}

// 只在可信指针和凭据同时提交之后清理旧对象，且始终持对象目录锁。
fn settle(store: &mut Store, group: &Group<'_>, source: Readback<'_>) -> io::Result<bool> {
    if group.records.is_empty() {
        return Ok(true);
    }
    let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    // 计划的所有步骤（包括 done）完成最终回读前仍拥有整组；取消只需释放 steps。
    if group.planned(&tx)? {
        return Ok(false);
    }
    let evidence = Evidence { db: &tx, dir: &store.objects };
    let interrupted = matches!(source, Readback::Interrupted { .. });
    let observed = readings(evidence, group, source)?;
    let Some(retired) = apply_readings(&tx, &group.records, (observed, interrupted))? else { return Ok(false) };
    group.consume(&tx)?;
    let committed = tx.commit().map_err(sql);
    committed?;
    retired.iter().try_for_each(|id| objects::release(store, id))?;
    Ok(true)
}
fn apply_readings(db: &Connection, records: &[Record], (observed, interrupted): (Readings, bool)) -> io::Result<Option<Vec<String>>> {
    match observed {
        // 后态已完整提交：先原子切换所有头，再释放原来的上一代。
        Readings::After => {
            let mut retired = Vec::new();
            for record in records {
                retired.extend(point(db, record.key(), record.after.as_deref())?);
            }
            Ok(Some(retired))
        }
        // 撤回只丢弃待发布对象，不移动当前头。
        Readings::Before if interrupted => Ok(Some(records.iter().filter_map(|record| record.after.clone()).collect())),
        _ => Ok(None),
    }
}

// 直接保存的回执不允许以“仍是前态”冒充成功；撤回由后续复查负责。
fn confirm(id: &str, actual: Readback<'_>) -> io::Result<()> {
    let mut store = Store::existing()?.ok_or_else(|| invalid("缺少恢复库"))?;
    store.with_objects(|store| {
        let group = Group::load(&store.db, id)?;
        if !settle(store, &group, actual)? {
            return Err(invalid("回读值不匹配凭据"));
        }
        Ok(())
    })
}

pub(crate) fn finish_batch(change: Option<String>, actual: &[Actual<'_>]) -> io::Result<()> {
    match change {
        Some(id) => confirm(&id, Readback::Batch(actual)).map_err(unprotected),
        None => Ok(()),
    }
}

// 单项回读不能确认多成员组，即使几个成员刚好拥有相同的值。
pub(super) fn finish_one(id: &str, actual: Option<&Value>) -> io::Result<()> {
    confirm(id, Readback::One(actual))
}
pub(super) fn reconcile(store: &mut Store, s: &mut Snapshot) -> io::Result<()> {
    reconcile_where(store, s, |_, _| true)
}

// 范围检查必须覆盖完整凭据组，不能结算某个 origin 能看到的子集。
// 只有独占交接能核对所有业务域；运行中的 Chromium 只核对当前 origin。
pub(super) fn reconcile_where(store: &mut Store, snapshot: &mut Snapshot, in_scope: impl Fn(&str, &str) -> bool) -> io::Result<()> {
    let failures = store.with_objects(|store| replay(store, snapshot, in_scope))?;
    snapshot.issues.extend(failures);
    Ok(())
}

type Issue = (String, String, String);

fn replay(store: &mut Store, snapshot: &Snapshot, in_scope: impl Fn(&str, &str) -> bool) -> io::Result<Vec<Issue>> {
    let mut failures = Vec::new();
    let ids = group_ids(&store.db)?;
    if ids.is_empty() {
        return Ok(failures);
    }
    // 没有待结算回执时不读任何对象；有回执时也只为这一轮建立一次布局见证。
    let observed = Observed::new(Evidence { db: &store.db, dir: &store.objects }, snapshot, false);
    for id in ids {
        let Some((affected, reason)) = reconcile_group(store, &id, (observed, &in_scope))? else { continue };
        failures.extend(affected.into_iter().map(|r| (r.kind, r.key, reason.clone())));
    }
    Ok(failures)
}

fn group_ids(db: &Connection) -> io::Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT id FROM receipts GROUP BY id ORDER BY min(rowid)").map_err(sql)?;
    let rows = stmt.query_map([], |row| row.get(0)).map_err(sql)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sql)
}

fn reconcile_group(
    store: &mut Store,
    id: &str,
    (observed, in_scope): (Observed<'_>, impl Fn(&str, &str) -> bool),
) -> io::Result<Option<(Vec<Record>, String)>> {
    let group = Group::load(&store.db, id)?;
    if !group.records.iter().all(|record| in_scope(&record.kind, &record.key)) {
        return Ok(None);
    }
    let relocating = group.includes_layout();
    if let Err(error) = settle(store, &group, Readback::Interrupted { observed, relocating }) {
        // 只隔离属于这笔事务的键。读错不证明提交或撤销，其他独立事务仍可核对。
        let reason = format!("业务回执无法核对：{error}");
        return Ok(Some((group.records, reason)));
    }
    Ok(None)
}

enum Readback<'a> {
    // 表示显式单项确认，不能用于其余成员未在同次回读中的事务。
    One(Option<&'a Value>),
    Batch(&'a [Actual<'a>]),
    Interrupted { observed: Observed<'a>, relocating: bool },
}

impl<'a> Readback<'a> {
    // 外层 None 表示无法核对，内层 None 表示该键确实不存在。
    fn lookup(&self, group: &Group<'_>, record: &Record) -> Option<Option<&'a Value>> {
        match self {
            Self::One(value) => (group.records.len() == 1).then_some(*value),
            Self::Batch(values) => values.iter().find(|(kind, key, _)| (*kind, *key) == record.key()).map(|row| row.2),
            Self::Interrupted { observed, relocating } => observed.snapshot_value(record.key(), *relocating),
        }
    }
}

#[derive(Clone, Copy)]
struct Observed<'a> {
    snapshot: &'a Snapshot,
    layout_changed: bool,
    database_read: bool,
    // 预览仅业务库时，非数据库成员保持未知，不能借全量快照默认其缺失。
    database_only: bool,
}

impl<'a> Observed<'a> {
    // 同一轮只读现场与布局完成绑定；不因为结算了布局凭据就重解释其他旧回执。
    fn new(evidence: Evidence<'_>, snapshot: &'a Snapshot, database_only: bool) -> Self {
        let (kind, key) = ("layout", "active");
        let layout = snapshot.items.iter().find(|item| item.kind == kind && item.key == key).map(|item| &item.value);
        // 未核验或与可信身份不同的位置不能证明其他域的缺失。
        let layout_changed = match (evidence.checked_head((kind, key)), layout) {
            (Ok(expected), Some(layout)) => {
                expected.is_some() && !evidence.same((kind, key), expected.as_deref(), Some(layout)).unwrap_or(false)
            }
            _ => true,
        };
        let database_read = snapshot.items.iter().any(|item| item.kind == business_db::KIND && item.key == business_db::KEY);
        Self { snapshot, layout_changed, database_read, database_only }
    }

    // 从错误卷、新空库或读取失败的范围得到的“缺失”，都不能自动结算。
    fn snapshot_value(&self, (kind, key): (&str, &str), relocating: bool) -> Option<Option<&'a Value>> {
        let database = business_db::is_kind(kind);
        let layout = (kind, key) == ("layout", "active");
        if (self.layout_changed && !relocating) || (self.database_only && !database && !layout) {
            return None;
        }
        if database && !self.database_read {
            return None;
        }
        let actual = self.unique_value((kind, key))?;
        let verified = if browser::is_kind(kind) {
            self.browser_witness((kind, key), actual.is_some())
        } else {
            database
                || (layout && (actual.is_some() || self.snapshot.layout_absent))
                || configuration::is_kind(kind)
                || resources::is_kind(kind)
                || (kind == game_files::KIND && actual.is_some())
        };
        verified.then_some(actual)
    }

    fn unique_value(&self, (kind, key): (&str, &str)) -> Option<Option<&'a Value>> {
        // 读取作用域先核对成功，避免把矛盾、重复或仍等待的投影当作删除。
        if !self.readable((kind, key)) {
            return None;
        }
        let mut values = self.snapshot.items.iter().filter(|item| item.kind == kind && item.key == key);
        let actual = values.next().map(|item| &item.value);
        if values.next().is_some() {
            return None;
        }
        // 描述符损坏时只剩目录别名，无法把未投影的游戏键确认为缺失。
        if actual.is_none()
            && kind == "local-game-package"
            && self.snapshot.issues.iter().any(|(k, key, _)| k == kind && key.starts_with("folder:"))
        {
            return None;
        }
        Some(actual)
    }

    fn readable(&self, (kind, key): (&str, &str)) -> bool {
        scan::blocked(self.snapshot, kind, key).is_none() && !self.snapshot.deferred.iter().any(|(s, k)| scan::covers((s, k), (kind, key)))
    }

    fn browser_witness(&self, (kind, key): (&str, &str), present: bool) -> bool {
        // 持有可信头却缺少实时值，可能只是档案不可读；不靠空观察确认删除。
        self.snapshot.witnesses.keys().any(|(k, member)| k == kind && member == key)
            && (present || !self.snapshot.held_browser_heads.iter().any(|(k, member, _)| k == kind && member == key))
    }
}
