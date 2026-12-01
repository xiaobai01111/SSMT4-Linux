//! 按键比较现场和可信头的并集。读取失败不是删除；报告只返回字段名称和世代。
//! 这里不持有任何业务锁；采集在比对之前完成，由调用方限定布局阶段。
mod baseline;
mod fields;
mod source;

pub(super) use baseline::{adopt_imports, import_blobs, initial_kind, seed};
pub(super) use fields::{changed_fields, equivalent, roles};
pub(super) use source::{blocked, capture_with_browser, covers};

use super::{Snapshot, comparison, fixed::Store, history, objects, package_issue, rebuild, sql};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use std::io;

pub(super) fn capture() -> io::Result<Snapshot> {
    capture_with_browser(true)
}

/// 页面只得到展示字段；现场和可信指纹保留给离线执行器核对选择是否过期。
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Row {
    pub id: String,
    pub kind: String,
    pub key: String,
    pub state: String,
    pub fields: Vec<String>,
    pub needs_configuration: Vec<String>,
    pub generation: i64,
    pub actions: Vec<&'static str>,
    pub reason: Option<String>,
    pub source: &'static str,
    // 对象摘要可能由低熵的私人配置生成，不能作为普通界面的展示字段。
    #[serde(skip)]
    pub actual: Option<String>,
    #[serde(skip)]
    pub trusted: Option<String>,
    #[serde(skip)]
    pub witness: Option<String>,
}
// 核对选择时在宿主持有同一轮现场快照；命令回执不跨边界携带这些值。
pub(super) struct Report {
    pub id: String,
    pub rows: Vec<Row>,
    pub snapshot: Snapshot,
    pub rebuild: Option<rebuild::Preview>,
}
impl Row {
    fn blocks_start(&self) -> bool {
        // 没有可信头的历史读错不必阻止原生启动，但关闭仍不能标为干净一致。
        let advisory = matches!(self.kind.as_str(), "credential" | "runtime" | "session") || self.source == "backup";
        let unverified = self.generation == 0
            && self.state == "unavailable"
            && (history::is_kind(&self.kind) || self.kind == super::directory_imports::KIND);
        !advisory && !unverified && !matches!(self.state.as_str(), "consistent" | "runtime-pending")
    }
}

impl Report {
    pub fn recovery(&self) -> bool {
        self.rows.iter().any(Row::blocks_start)
    }

    pub(super) fn startup_reason(&self) -> Option<&str> {
        self.rows.iter().filter(|r| r.blocks_start()).find_map(|r| r.reason.as_deref())
    }
}

/// 状态采用独立协议；缺键和无法解析必须分开，以免把损坏的初始化标识当成第一次启动。
pub(super) fn state<T: serde::de::DeserializeOwned>(db: &Connection, k: &str) -> io::Result<Option<T>> {
    let found = db.query_row("SELECT value FROM state WHERE name=?", [k], |r| r.get::<_, String>(0));
    let stored = found.optional().map_err(sql)?;
    stored.as_deref().map(serde_json::from_str).transpose().map_err(Into::into)
}
/// 由调用方限定事务范围；会话状态可在不切换业务可信头时单独更新。
pub(super) fn save(db: &Connection, k: &str, v: impl Serialize) -> io::Result<()> {
    let encoded = serde_json::to_string(&v)?;
    let sql_text = "INSERT INTO state VALUES(?,?) ON CONFLICT(name) DO UPDATE SET value=excluded.value";
    let saved = db.execute(sql_text, params![k, encoded]);
    saved.map(drop).map_err(sql)
}

pub(super) fn build(store: &Store, mut s: Snapshot) -> io::Result<Report> {
    package_issue::bind(store, &mut s)?;
    let rows = comparison::rows(store, &s)?;
    // 报告 ID 绑定两个世代和见证；未选项目变化也会使整份旧报告过期。
    let version = rows.iter().map(|r| (&r.id, &r.state, &r.actual, &r.trusted, &r.witness, &r.reason, r.generation)).collect::<Vec<_>>();
    let rebuild = rebuild::preview(store, &s, &rows)?;
    let id = objects::digest(&serde_json::to_vec(&(version, rebuild.as_ref().map(|r| &r.fingerprint)))?);
    Ok(Report { id, rows, snapshot: s, rebuild })
}
// 来源参与稳定 ID，因此同一键的 `.bak` 和可信头可以独立选择。
pub(super) fn id(k: &str, key: &str, source: &str) -> String {
    objects::digest(&serde_json::to_vec(&(k, key, source)).expect("字符串可编码"))
}
