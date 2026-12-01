//! 重建是独立的整库操作，不把未知 SQL 解释成数据，也不复用逐项还原的授权。
use super::{Item, Snapshot, business_db, directions, directory_imports, fixed::Store, history, installs, objects, scan::Row};
use serde::Serialize;
use std::{collections::BTreeMap, io};

pub(super) enum Origin {
    Missing,
    Known,
    Readable,
    Blocked(String),
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Trusted,
    Original,
    Unavailable,
    Archive,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    kind: String,
    key: String,
    status: Status,
    needs_configuration: Vec<String>,
    // 界面只看来源。稳定键、操作和正文都由这次报告推导，不能以 IPC 参数替换。
    #[serde(skip)]
    choice: Option<(usize, &'static str)>,
}

impl Entry {
    fn remaining(origin: &Origin) -> Self {
        // 无法枚举缺失的行；仅完整识别的旧库可迁出其余未投影的已知表。
        let status = if matches!(origin, Origin::Known) { Status::Original } else { Status::Unavailable };
        // 通配项只供展示，绝不授予恢复整个表或执行 SQL 的权限。
        Self { kind: business_db::KIND.into(), key: "*".into(), status, needs_configuration: Vec::new(), choice: None }
    }
}

#[derive(Serialize)]
pub(super) struct Preview {
    items: Vec<Entry>,
    pub blocker: Option<String>,
    // 含原库、日志和卷的见证；即使两次预览的文案一样也可能需要重新确认。
    #[serde(skip)]
    pub fingerprint: String,
}

impl Preview {
    pub fn choices<'a>(&'a self, rows: &'a [Row]) -> impl Iterator<Item = (&'a Row, &'static str)> + 'a {
        self.items.iter().filter_map(|e| e.choice.map(|(i, action)| (&rows[i], action)))
    }
}

impl Origin {
    fn blocker(&self, schema: &Row, snapshot: &Snapshot) -> Option<String> {
        if let Self::Blocked(reason) = self {
            return Some(reason.clone());
        }
        // 缺文件也有父目录的身份；没有见证不能承诺稍后切换同一卷。
        if schema.witness.is_none() {
            return Some("无法验证原库与配置目录身份".into());
        }
        snapshot.issues.iter().find(|(k, _, _)| k != business_db::KIND && database_scope(k)).map(|i| i.2.clone())
    }

    fn fallback(&self, row: &Row) -> (Status, Option<&'static str>) {
        // 只有新发现的、确实投影过的行能从可读原库补齐；旧库不能撤销已确认的删除。
        match (self, row.generation, row.actual.is_some()) {
            (Self::Known | Self::Readable, 0, true) => (Status::Original, Some("original")),
            _ => (Status::Unavailable, None),
        }
    }

    fn choice(&self, row: &Row) -> (Status, Option<&'static str>) {
        // 只读历史不进入执行步骤；新库已存在的终态记录由结算器单独归档。
        if history::is_kind(&row.kind) {
            return (Status::Archive, None);
        }
        if row.kind == business_db::KIND {
            let status = if row.trusted.is_some() { Status::Trusted } else { Status::Original };
            return (status, Some("rebuild"));
        }
        if has_target(row) {
            return (Status::Trusted, Some("restore"));
        }
        self.fallback(row)
    }
}

fn database_scope(kind: &str) -> bool {
    business_db::is_kind(kind) || history::is_kind(kind)
}

fn has_target(row: &Row) -> bool {
    // 并非所有适配器都有删除语义，不能仅凭一个空指针删除业务行。
    row.trusted.is_some() || row.generation > 0 && directions::allows_tombstone(&row.kind)
}

struct Evidence<'a> {
    store: &'a Store,
    // 原库补取的导入也要核对实际目录。键借自这次快照，不复制正文或反复搜索全库。
    imports: BTreeMap<&'a str, &'a Item>,
}

impl Evidence<'_> {
    fn physical(&self, row: &Row, action: &str) -> io::Result<Option<String>> {
        if action == "original" {
            return Ok(self.imports.get(row.key.as_str()).filter(|_| row.kind == directory_imports::KIND).and_then(|item| validate(item)));
        }
        let Some(digest) = row.trusted.as_deref() else { return Ok(None) };
        if action != "restore" || !(installs::is_kind(&row.kind) || row.kind == directory_imports::KIND) {
            return Ok(None);
        }
        // 实际还原和预览共用同一份收据、目录身份及工作区检查。
        let value = objects::value(&self.store.objects, digest)?;
        Ok(validate(&Item { kind: row.kind.clone(), key: row.key.clone(), value }))
    }

    fn obstruction(&self, row: &Row, action: Option<&str>) -> io::Result<Option<String>> {
        if let Some(action) = action {
            return self.physical(row, action);
        }
        let conflict = row.actual.is_some() && row.generation > 0 && !history::is_kind(&row.kind);
        Ok(conflict.then(|| format!("{} / {} 的原库记录与已确认删除冲突", row.kind, row.key)))
    }
}

fn validate(item: &Item) -> Option<String> {
    directions::validate_target(item).err().map(|e| e.to_string())
}

fn initial(origin: &Origin, schema: &Row, input: (&Snapshot, &[Row])) -> Preview {
    let (snapshot, rows) = input;
    let blocker = origin.blocker(schema, snapshot).or_else(|| {
        // 布局本身须先处理，不能把另一个根的合法对象用作本次原件。
        rows.iter().any(|r| r.kind == "layout" && r.state != "consistent").then(|| "请先核对活动存储位置".into())
    });
    Preview { items: Vec::new(), blocker, fingerprint: String::new() }
}

fn eligible_schema<'a>(origin: &Origin, rows: &'a [Row]) -> Option<&'a Row> {
    // 初次启动没有恢复点，不把未初始化的空目录报告成待重建的数据库。
    rows.iter()
        .find(|r| r.kind == business_db::KIND && r.key == business_db::KEY)
        .filter(|r| !matches!(origin, Origin::Missing) || r.trusted.is_some())
}

pub(super) fn preview(store: &Store, snapshot: &Snapshot, rows: &[Row]) -> io::Result<Option<Preview>> {
    let Some(origin) = &snapshot.rebuild else { return Ok(None) };
    let Some(schema) = eligible_schema(origin, rows) else { return Ok(None) };
    let imports = snapshot.items.iter().filter(|i| i.kind == directory_imports::KIND).map(|i| (i.key.as_str(), i)).collect();
    let evidence = Evidence { store, imports };
    let mut preview = initial(origin, schema, (snapshot, rows));
    // 指纹包含被跳过的历史项，使确认后的终态变化也能使整份报告失效。
    let mut versions = Vec::new();
    for (i, row) in rows.iter().enumerate().filter(|(_, r)| r.source == "trusted" && database_scope(&r.kind)) {
        // 一个阻断项使整份计划不可提交；其他项目仍保留其来源供用户检查。
        let (mut status, action) = origin.choice(row);
        if let Some(reason) = evidence.obstruction(row, action)? {
            preview.blocker.get_or_insert(reason);
            status = Status::Unavailable;
        }
        preview.items.push(Entry {
            kind: row.kind.clone(),
            key: row.key.clone(),
            status,
            needs_configuration: row.needs_configuration.clone(),
            choice: action.map(|a| (i, a)),
        });
        versions.push((&row.id, &row.trusted, &row.actual, &row.witness, row.generation));
    }
    preview.items.push(Entry::remaining(origin));
    preview.fingerprint = objects::digest(&serde_json::to_vec(&(&versions, &preview))?);
    Ok(Some(preview))
}
