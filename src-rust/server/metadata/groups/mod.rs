//! 一次源事务只对应一个凭据组。任一键处于第三种状态，都不能部分认可其余键。
use super::{
    Snapshot, business_db,
    fixed::Store,
    history, invalid, objects,
    receipts::{advance, head, unprotected},
    scan::{self, equivalent},
    sql,
};
use rusqlite::{Connection, TransactionBehavior};
use serde_json::Value;
use std::{fs::File, io};

mod prepare;
pub(crate) use prepare::{prepare_batch, prepare_deletion};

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
struct Record {
    kind: String,
    key: String,
    before: Option<String>,
    after: Option<String>,
}

impl Record {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        let kind = row.get(0)?;
        let key = row.get(1)?;
        let before = row.get(2)?;
        let after = row.get(3)?;
        Ok(Self { kind, key, before, after })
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
        let rows = stmt.query_map([id], Record::from_row).map_err(sql)?;
        let records = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
        if records.is_empty() {
            return Err(invalid("待确认凭据不存在"));
        }
        Ok(Self { id, records })
    }
}

// 有的业务角色在保存后才分配；用领域等价关系而不是未规范化的原文比较。
fn same(dir: &File, id: Option<&str>, value: Option<&Value>) -> io::Result<bool> {
    // 等价判断本身不会把缺失原件或反序列化错误变成“不匹配”。
    let old = id.map(|id| objects::value(dir, id)).transpose()?;
    Ok(equivalent(old.as_ref(), value))
}

// 不匹配只是保持待决；不为源的第三种状态编造撤销或保存。
enum Decision {
    Publish,
    Withdraw,
    Hold,
}

struct Evidence<'a> {
    db: &'a Connection,
    dir: &'a File,
}

impl Evidence<'_> {
    // 先复核可信头，即使这轮没有拿到回读也不能悄悄忽略已经过期的成员。
    fn confirm_head(&self, record: &Record) -> io::Result<()> {
        if head(self.db, &record.kind, &record.key)? != record.before {
            return Err(invalid("业务事务的可信头已改变"));
        }
        Ok(())
    }

    fn compare(&self, record: &Record, actual: Option<&Value>) -> io::Result<(bool, bool)> {
        let before = same(self.dir, record.before.as_deref(), actual)?;
        let after = same(self.dir, record.after.as_deref(), actual)?;
        Ok((before, after))
    }
}

// 整组回读必须完全一致；只有中断核对能在读回前态时撤回准备记录。
fn decide(evidence: Evidence<'_>, group: &Group<'_>, source: Readback<'_>) -> io::Result<Decision> {
    let (mut before, mut after) = (true, true);
    for record in &group.records {
        evidence.confirm_head(record)?;
        let Some(actual) = source.lookup(group, record) else {
            return Ok(Decision::Hold);
        };
        let (matches_before, matches_after) = evidence.compare(record, actual)?;
        before &= matches_before;
        after &= matches_after;
        // 同组一部分等于前态、另一部分等于后态时，不能拆成两笔提交。
    }
    let interrupted = matches!(source, Readback::Interrupted { .. });
    Ok(match (before, after, interrupted) {
        (_, true, _) => Decision::Publish,
        (true, false, true) => Decision::Withdraw,
        _ => Decision::Hold,
    })
}

// 只在可信指针和凭据同时提交之后清理旧对象，且始终持对象目录锁。
fn settle(store: &mut Store, group: Group<'_>, source: Readback<'_>) -> io::Result<bool> {
    let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let evidence = Evidence { db: &tx, dir: &store.objects };
    let decision = decide(evidence, &group, source)?;
    let retired = match decision {
        Decision::Hold => return Ok(false),
        // 后态已完整提交：先原子切换所有头，再释放原来的上一代。
        Decision::Publish => advance_group(&tx, &group.records)?,
        // 撤回只丢弃待发布对象；当前头和历史都不写。
        Decision::Withdraw => group.records.into_iter().filter_map(|record| record.after).collect(),
    };
    let deleted = tx.execute("DELETE FROM receipts WHERE id=?", [group.id]).map_err(sql)?;
    debug_assert!(deleted > 0, "loaded group cannot disappear under its directory lock");
    let committed = tx.commit().map_err(sql);
    committed?;
    retired.iter().try_for_each(|id| objects::release(store, id))?;
    Ok(true)
}
fn advance_group(db: &Connection, records: &[Record]) -> io::Result<Vec<String>> {
    let mut retired = Vec::new();
    for record in records {
        retired.extend(advance(db, record.key(), record.after.as_deref())?);
    }
    Ok(retired)
}

// 直接保存的回执不允许以“仍是前态”冒充成功；撤回由后续复查负责。
fn confirm(id: &str, actual: Readback<'_>) -> io::Result<()> {
    let mut store = Store::existing()?.ok_or_else(|| invalid("缺少恢复库"))?;
    store.with_objects(|store| {
        let group = Group::load(&store.db, id)?;
        if !settle(store, group, actual)? {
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
pub(super) fn reconcile(store: &mut Store, s: &Snapshot) -> io::Result<()> {
    reconcile_where(store, s, |_, _| true)
}

// 范围检查必须覆盖完整凭据组，不能结算某个 origin 能看到的子集。
// 只有独占交接能核对所有业务域；运行中的 Chromium 只核对当前 origin。
pub(super) fn reconcile_where(store: &mut Store, snapshot: &Snapshot, in_scope: impl Fn(&str, &str) -> bool) -> io::Result<()> {
    store.with_objects(|store| {
        let observed = Observed::new(store, snapshot)?;
        let ids = group_ids(&store.db)?;
        ids.iter().try_for_each(|id| reconcile_group(store, id, (observed, &in_scope)))
    })
}

fn group_ids(db: &Connection) -> io::Result<Vec<String>> {
    let mut stmt = db.prepare("SELECT id FROM receipts GROUP BY id ORDER BY min(rowid)").map_err(sql)?;
    let rows = stmt.query_map([], |row| row.get(0)).map_err(sql)?;
    rows.collect::<rusqlite::Result<_>>().map_err(sql)
}

fn reconcile_group(store: &mut Store, id: &str, (observed, in_scope): (Observed<'_>, impl Fn(&str, &str) -> bool)) -> io::Result<()> {
    let group = Group::load(&store.db, id)?;
    if !group.records.iter().all(|record| in_scope(&record.kind, &record.key)) {
        return Ok(());
    }
    let relocating = group.records.iter().any(|record| record.kind == "layout");
    settle(store, group, Readback::Interrupted { observed, relocating }).map(drop)
}

enum Readback<'a> {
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
    database_absent: bool,
}

impl<'a> Observed<'a> {
    // 同一轮只读现场与布局完成绑定；不因为结算了布局凭据就重解释其他旧回执。
    fn new(store: &Store, snapshot: &'a Snapshot) -> io::Result<Self> {
        let layout = snapshot.items.iter().find(|item| item.kind == "layout").map(|item| &item.value);
        let expected = head(&store.db, "layout", "active")?;
        let layout_changed = expected.is_some() && !same(&store.objects, expected.as_deref(), layout)?;
        let database_absent =
            head(&store.db, "database", "schema")?.is_some() && !snapshot.items.iter().any(|item| item.kind == "database");
        Ok(Self { snapshot, layout_changed, database_absent })
    }

    // 从错误卷、新空库或读取失败的范围得到的“缺失”，都不能自动结算。
    fn snapshot_value(&self, (kind, key): (&str, &str), relocating: bool) -> Option<Option<&'a Value>> {
        if self.layout_changed && !relocating {
            return None;
        }
        if self.database_absent && (business_db::is_kind(kind) || history::is_kind(kind)) {
            return None;
        }
        if scan::blocked(self.snapshot, kind, key).is_some() {
            return None;
        }
        Some(self.snapshot.items.iter().find(|item| item.kind == kind && item.key == key).map(|item| &item.value))
    }
}
