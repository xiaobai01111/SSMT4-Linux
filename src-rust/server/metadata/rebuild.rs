//! 重建是独立的整库操作，不把未知 SQL 解释成数据，也不复用逐项还原的授权。
mod entry;
mod evidence;

use super::{Snapshot, business_db, fixed::Store, invalid, objects, rebuild_receipt::Item, scan::Row};
use entry::{Entry, Status};
use evidence::Evidence;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, io};

pub(super) const RECEIPT_BLOCKER: &str = "数据库仍有未核对的业务回执；请先核对原存储位置和整组项目，再重建数据库";

/// 故障形状决定结构能否重建，业务行仍须独立核验。
pub(super) enum Origin {
    Missing,
    Reset,
    Unreadable,
    Known,
    Readable,
    Blocked(String),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Preview {
    items: Vec<Entry>,
    pub blocker: Option<String>,
    schema_only: bool,
    // 应用绑定原库整组证据、布局和入选键，不被无关离线对象的变化阻断。
    #[serde(skip)]
    pub source_fingerprint: String,
    // 含原库、日志和卷的见证；即使两次预览的文案一样也可能需要重新确认。
    #[serde(skip)]
    pub fingerprint: String,
}

pub(super) const RECEIPT_SCOPE: &str = "databaseRebuildScope";

// 序号对应确认清单；只保存未选范围和步骤的顺序，不把预览当作成功证据。
#[derive(Deserialize, Serialize)]
pub(super) struct ReceiptScope {
    pub selected: Vec<usize>,
    pub omitted: Vec<Item>,
}

impl Preview {
    pub fn choices<'a, 'id>(&self, rows: &'a [Row], ids: impl IntoIterator<Item = &'id str>) -> io::Result<Vec<(&'a Row, &'static str)>> {
        let selected = unique_ids(ids)?;
        if selected.is_empty() && !self.schema_only {
            return Err(invalid("尚未选择可用的数据库重建项目"));
        }
        let steps = self.items.iter().filter_map(|entry| entry.selected(rows, &selected).transpose()).collect::<io::Result<Vec<_>>>()?;
        // 少一个步骤就表示调用者提供了不可用或不在该报告中的 ID。
        if steps.len() != selected.len() + 1 {
            return Err(invalid("数据库重建项目不可用或不属于此报告"));
        }
        Ok(steps)
    }

    pub fn receipt_scope<'a>(&self, ids: impl IntoIterator<Item = &'a str>) -> io::Result<ReceiptScope> {
        let selected = ids.into_iter().collect();
        let mut scope = ReceiptScope { selected: Vec::new(), omitted: Vec::new() };
        for (index, entry) in self.items.iter().enumerate() {
            let number = index + 1;
            if let Some(item) = entry.omission(number, &selected)? {
                scope.omitted.push(item);
            } else {
                scope.selected.push(number);
            }
        }
        Ok(scope)
    }
}

// 同一恢复项不能靠重复提交决定写入次数或关系顺序。
fn unique_ids<'a>(ids: impl IntoIterator<Item = &'a str>) -> io::Result<BTreeSet<&'a str>> {
    let mut selected = BTreeSet::new();
    if ids.into_iter().any(|id| !selected.insert(id)) {
        return Err(invalid("数据库重建项目重复"));
    }
    Ok(selected)
}

impl Origin {
    fn blocker(&self, schema: &Row) -> Option<String> {
        if let Self::Blocked(reason) = self {
            return Some(reason.clone());
        }
        // 缺文件也有父目录的身份；没有见证不能承诺稍后切换同一卷。
        if schema.witness.is_none() {
            return Some("无法验证原库与配置目录身份".into());
        }
        schema.damaged.then(|| "数据库结构的可信对象不可用，不能发布新库".into())
    }

    fn rebuild_blocker(&self, schema: &Row, rows: &[Row], layout: Option<&Row>) -> Option<String> {
        // 待核对的业务回执优先于结构与布局提示；重建不能替它结算。
        if rows.iter().any(|row| business_db::is_kind(&row.kind) && row.receipt_group.is_some()) {
            return Some(RECEIPT_BLOCKER.into());
        }
        self.blocker(schema).or_else(|| layout.filter(|r| r.state != "consistent").map(|_| "请先核对活动存储位置".into()))
    }

    fn fallback(&self, row: &Row) -> (Status, Option<&'static str>) {
        // 有可核验的原库行才可补取；旧库不能撤销已确认的删除。
        match (self, row.generation, row.actual.is_some()) {
            (Self::Known | Self::Readable | Self::Reset | Self::Missing | Self::Unreadable, 0, true) => {
                (Status::Original, Some("original"))
            }
            _ => (Status::Unavailable, None),
        }
    }

    fn choice(&self, row: &Row) -> (Status, Option<&'static str>) {
        if row.damaged || row.state == "runtime-pending" || row.receipt_group.is_some() {
            return (Status::Unavailable, None);
        }
        if row.kind == business_db::KIND {
            let status = if row.trusted.is_some() { Status::Trusted } else { Status::Original };
            return (status, Some("rebuild"));
        }
        // 重置保有可用的结构和默认值，不要求用户重选已经在原库里的相同值。
        if matches!(self, Self::Reset) && row.state == "consistent" {
            return (Status::Original, None);
        }
        if row.trusted.is_some() {
            return (Status::Trusted, Some("restore"));
        }
        self.fallback(row)
    }
}

fn initial(origin: &Origin, schema: &Row, rows: &[Row]) -> io::Result<Preview> {
    let layout = rows.iter().find(|r| r.kind == "layout" && r.source == "trusted");
    let blocker = origin.rebuild_blocker(schema, rows, layout);
    // 只绑定活动布局的实际值与见证，不把展示状态写入来源摘要。
    let source = (&schema.trusted, &schema.actual, &schema.witness, schema.generation, layout.map(|row| (&row.actual, &row.witness)));
    let source_fingerprint = objects::digest(&serde_json::to_vec(&source)?);
    Ok(Preview { items: Vec::new(), blocker, schema_only: false, source_fingerprint, fingerprint: String::new() })
}

fn eligible_schema<'a>(origin: &Origin, rows: &'a [Row]) -> Option<&'a Row> {
    // 初次启动没有恢复点，不把未初始化的空目录报告成待重建的数据库。
    rows.iter()
        .find(|r| r.source == "trusted" && r.kind == business_db::KIND && r.key == business_db::KEY)
        .filter(|r| eligible_origin(origin, r))
        .filter(|r| r.actual.is_none() || rows.iter().any(lost_record))
}

fn eligible_origin(origin: &Origin, row: &Row) -> bool {
    row.trusted.is_some() || !matches!(origin, Origin::Missing | Origin::Unreadable | Origin::Reset)
}

fn lost_record(row: &Row) -> bool {
    // 完整结构且没有业务损失的健康空库不进入重建流程。
    row.source == "trusted"
        && business_db::is_kind(&row.kind)
        && row.kind != business_db::KIND
        && row.trusted.is_some()
        && row.actual != row.trusted
}

pub(super) fn preview(store: &Store, snapshot: &Snapshot, rows: &[Row]) -> io::Result<Option<Preview>> {
    let Some(origin) = &snapshot.rebuild else { return Ok(None) };
    let Some(schema) = eligible_schema(origin, rows) else { return Ok(None) };
    let evidence = Evidence::new(store, &snapshot.items);
    let mut preview = initial(origin, schema, rows)?;
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.source == "trusted" && business_db::is_kind(&r.kind)) {
        preview.items.push(Entry::new((i, row), origin, &evidence));
    }
    entry::link_imports(&mut preview.items, rows, &evidence);
    preview.schema_only =
        preview.blocker.is_none() && !matches!(origin, Origin::Reset) && preview.items.iter().all(|entry| entry.id.is_none());
    // 无可选业务项时，仅实际缺失结构的预览可以接受空选择。
    preview.items.push(Entry::remaining(origin));
    preview.fingerprint = objects::digest(&serde_json::to_vec(&(&preview.source_fingerprint, &preview))?);
    Ok(Some(preview))
}
