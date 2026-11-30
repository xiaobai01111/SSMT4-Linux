//! 一行对应一个有归属的业务键。读取失败和经过核实的缺失不能使用同一个动作集合。
mod inventory;

use super::{
    Item, Snapshot,
    directions::{self, Context},
    fixed::Store,
    objects, receipts,
    scan::{self, Row, changed_fields, equivalent, id, roles},
};
use inventory::{Inventory, Versions};
use serde_json::Value;
use std::{fs::File, io};

type Key = (String, String);

// 有可信布局时才比较活动位置；首次升级没有可信头，仍按原目录采集。
fn layout_changed(rows: &Inventory) -> io::Result<bool> {
    let key = ("layout".into(), "active".into());
    let trusted = rows.get(&key).filter(|v| v.generation != 0);
    let Some(v) = trusted else {
        return Ok(false);
    };
    let digest = receipts::fingerprint(v.actual.map(|i| &i.value))?;
    Ok(digest != v.digest)
}

// 每次比较只使用同一份现场快照；选择完成后仍由执行器重新核验。
struct Comparison<'a> {
    context: Context<'a>,
    objects: &'a File,
    schema: Key,
}

impl Comparison<'_> {
    fn row(&self, pair: Key, sides: Versions) -> io::Result<(Row, Option<Row>)> {
        let s = self.context.snapshot;
        let current = sides.actual.map(|i| &i.value);
        // 可信对象读取会核对摘要，错误不能降格为没有可信头。
        let old = sides.digest.as_deref().map(|d| objects::value(self.objects, d)).transpose()?;
        let (kind, key) = (&pair.0, &pair.1);
        let reason = self.context.reason((kind, key), sides.actual.is_some());
        // 当域中的写者还持锁时，不把暂时缺失的子项当作用户删除。
        let deferred = s.deferred.iter().any(|(a, b)| scan::covers((a, b), (kind, key)));
        let state = if deferred { "runtime-pending" } else { directions::state(reason.is_some(), current, old.as_ref()) };
        // 损坏库里某一行未必可读；绑定整组主库/日志的现场指纹，避免换库后写入旧选择。
        let found = s.witnesses.get(&pair);
        let witness = found.or_else(|| self.database_witness(kind)).cloned();
        // 可见字段是差异名；两个原始摘要和见证只供计划绑定使用。
        let mut row = Row {
            id: id(kind, key, "trusted"),
            state: state.into(),
            generation: sides.generation,
            fields: changed_fields(old.as_ref(), current),
            needs_configuration: roles(old.as_ref(), current),
            source: "trusted",
            trusted: sides.digest,
            actual: receipts::fingerprint(current)?,
            actions: Vec::new(),
            reason,
            witness,
            kind: pair.0,
            key: pair.1,
        };
        // 先确定可信候选的方向；备份不能绕过位置不一致与锁争用。
        self.context.set(&mut row, sides.actual, old);
        let candidate = sides.backup.filter(|_| !self.context.layout_changed && !deferred);
        let backup = Self::backup(&row, candidate, current)?;
        Ok((row, backup))
    }

    // 仅库内对象继承主库见证，配置文件和外部安装不能靠 SQLite 身份授权。
    fn database_witness(&self, kind: &str) -> Option<&String> {
        if super::business_db::is_kind(kind) {
            return self.context.snapshot.witnesses.get(&self.schema);
        }
        None
    }

    fn backup(row: &Row, candidate: Option<&Item>, current: Option<&Value>) -> io::Result<Option<Row>> {
        let Some(item) = candidate else {
            return Ok(None);
        };
        // 只保留确有差异的候选。原件不可读时还必须有可验证的保全见证。
        if equivalent(current, Some(&item.value)) || (row.reason.is_some() && row.witness.is_none()) {
            return Ok(None);
        }
        // 有效备份是独立候选，不能把它当作当前头或仅因它存在而阻止启动。
        let (actions, reason) = match directions::validate_target(item) {
            Ok(()) => (vec!["restore"], row.reason.clone()),
            Err(error) => (Vec::new(), Some(error.to_string())),
        };
        let state = if current.is_none() { "missing" } else { "changed" };
        Ok(Some(Row {
            id: id(&row.kind, &row.key, "backup"),
            kind: row.kind.clone(),
            key: row.key.clone(),
            generation: row.generation,
            source: "backup",
            state: state.into(),
            fields: changed_fields(Some(&item.value), current),
            needs_configuration: roles(Some(&item.value), current),
            actions,
            reason,
            // 备份是另一个可信指纹，仍绑定同一现场和同一对象世代。
            trusted: receipts::fingerprint(Some(&item.value))?,
            actual: row.actual.clone(),
            witness: row.witness.clone(),
        }))
    }
}

pub(super) fn rows(store: &Store, s: &Snapshot) -> io::Result<Vec<Row>> {
    let entries = inventory::load(store, s)?;
    let schema = ("database".into(), "schema".into());
    // 真正缺失/损坏的是经过登记的库；全新用户没有可信库代次。
    let active_schema = entries.get(&schema);
    let context = Context {
        snapshot: s,
        layout_changed: layout_changed(&entries)?,
        database_missing: active_schema.is_some_and(|v| v.generation > 0 && v.actual.is_none()),
    };
    let compare = Comparison { context, objects: &store.objects, schema };
    // BTreeMap 保证稳定的键顺序；不同来源的候选紧跟其可信行。
    let mut rows = Vec::with_capacity(entries.len() + s.backups.len());
    for (key, entry) in entries {
        let (row, backup) = compare.row(key, entry)?;
        rows.push(row);
        rows.extend(backup);
    }
    Ok(rows)
}
