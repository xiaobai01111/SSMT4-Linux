//! 按键比较现场和可信头的并集。读取失败不是删除；报告只返回字段名称和世代。
//! 这里不持有任何业务锁；采集在比对之前完成，由调用方限定布局阶段。
mod baseline;
mod fields;
mod source;

pub(in crate::server::metadata) use super::groups::receipt_groups;
pub(super) use baseline::{adopt_home_games, adopt_imports, import_blobs, initial_kind, seed, seed_defaults};
pub(super) use fields::{changed_fields, equivalent, equivalent_for, roles};
pub(super) use source::{blocked, capture_between, capture_with_browser, covers, resource_busy};

use super::{Snapshot, browser, comparison, configuration, fixed::Store, objects, package_issue, rebuild, sql};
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
    // 无待结回执的行不额外发送空组；界面只按本轮实际存在的组联动选择。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_group: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receipt_state: Option<&'static str>,
    #[serde(skip)]
    pub receipt_database: Option<(u64, u64)>,
    // 对象摘要可能由低熵的私人配置生成，不能作为普通界面的展示字段。
    #[serde(skip)]
    pub actual: Option<String>,
    #[serde(skip)]
    pub trusted: Option<String>,
    #[serde(skip)]
    pub witness: Option<String>,
    // 历史选择还绑定损坏的最新对象；包括实际字节的见证只在宿主使用。
    #[serde(skip)]
    pub latest_fault: Option<String>,
    // 检查缓存保留报告与故障的绑定；页面只显示此项是否能维修。
    #[serde(rename = "repairableGameEvidence", skip_serializing_if = "Option::is_none", serialize_with = "game_evidence_available")]
    pub game_evidence: Option<String>,
    // 可信内容损坏与业务源离线是不同状态；见证不能把坏对象变回可选目标。
    #[serde(skip)]
    pub damaged: bool,
}

fn game_evidence_available<S: serde::Serializer>(binding: &Option<String>, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bool(binding.is_some())
}
// 核对选择时在宿主持有同一轮现场快照；命令回执不跨边界携带这些值。
pub(super) struct Report {
    pub id: String,
    pub rows: Vec<Row>,
    pub snapshot: Snapshot,
    pub rebuild: Option<rebuild::Preview>,
    pub browser_profile_rebuild: Option<browser::ProfilePreview>,
}
impl Row {
    pub(super) fn resource_pending(&self) -> bool {
        self.state == "runtime-pending" && self.reason.as_deref() == Some(super::resources::BUSY_REASON)
    }

    pub(super) fn blocks_start(&self) -> bool {
        if self.source != "trusted" || matches!(self.state.as_str(), "consistent" | "excluded" | "runtime-pending") {
            return false;
        }
        // 未认可的 Dock 或外盘现场仍可供选择，不把它们算成失去过的可信数据。
        match self.kind.as_str() {
            "runtime" | "session" | super::game_files::KIND => false,
            configuration::HOME => self.generation > 0 || self.state == "corrupted",
            super::directory_imports::KIND if self.state == "unavailable" => self.generation > 0,
            _ => true,
        }
    }
}

impl Report {
    pub fn recovery(&self) -> bool {
        self.browser_profile_rebuild.is_some() || self.rows.iter().any(|row| self.blocks(row))
    }

    pub(super) fn blocks(&self, row: &Row) -> bool {
        row.blocks_start() && !held_browser_head(&self.snapshot, row)
    }

    pub(super) fn resource_pending(&self) -> bool {
        self.snapshot.issues.iter().any(|(_, _, reason)| reason == super::resources::BUSY_REASON)
    }

    // 阻断原因与启动判断使用同一过滤器；不可用旧页面的缺测会被排除。
    pub(super) fn startup_reason(&self) -> Option<&str> {
        if self.browser_profile_rebuild.is_some() {
            return Some("原 Chromium 档案缺失、已重置或无法核验");
        }
        self.rows.iter().filter(|r| self.blocks(r)).find_map(|r| r.reason.as_deref())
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
    if !s.issues.iter().any(|(kind, _, _)| kind == "recovery-plan") && super::plan::unbound_source(&store.db)? {
        s.issues.push(("recovery-plan".into(), "pending".into(), super::plan::stale().to_string()));
    }
    build_in_scope(store, s, false)
}

pub(super) fn build_database(store: &Store, s: Snapshot) -> io::Result<Report> {
    build_in_scope(store, s, true)
}

fn build_in_scope(store: &Store, mut s: Snapshot, database_only: bool) -> io::Result<Report> {
    package_issue::bind(store, &mut s)?;
    let mut rows = comparison::rows(store, &s, database_only)?;
    let browser_profile_rebuild = browser_preview(store, &s, &rows)?;
    for row in &mut rows {
        restrict_browser(row, &s, browser_profile_rebuild.is_some());
    }
    // 确认必须绑定报告中的原库身份，不能仅凭内容相同就换到另一份库。
    let mut receipts = Vec::new();
    let mut historical = Vec::new();
    let version = rows
        .iter()
        .map(|r| {
            if let Some(group) = &r.receipt_group {
                receipts.push((&r.id, group, r.receipt_state, r.receipt_database));
            }
            if let Some(fault) = r.latest_fault.as_ref().or(r.game_evidence.as_ref()) {
                historical.push((&r.id, fault));
            }
            (&r.id, &r.state, &r.actual, &r.trusted, &r.witness, &r.reason, r.generation)
        })
        .collect::<Vec<_>>();
    let rebuild = rebuild::preview(store, &s, &rows)?;
    let previews = (rebuild.as_ref().map(|r| &r.fingerprint), browser_profile_rebuild.as_ref().map(|p| &p.fingerprint));
    // 预览与回执绑定同一报告 ID，防止在两次检查之间混用选择。
    let encoded = serde_json::to_vec(&(version, previews, receipts, historical, s.database_file, s.database_birth))?;
    let id = objects::digest(&encoded);
    Ok(Report { id, rows, snapshot: s, rebuild, browser_profile_rebuild })
}

fn browser_preview(store: &Store, snapshot: &Snapshot, rows: &[Row]) -> io::Result<Option<browser::ProfilePreview>> {
    if !snapshot.suspect_browser_profile {
        return Ok(None);
    }
    let Some(mut preview) = browser::preview_profile(store)? else { return Ok(None) };
    // 即使部分档案记录完整，布局改变也不能把它们发布到另一块盘上的同名目录。
    if rows.iter().any(|r| r.kind == "layout" && r.source == "trusted" && r.state != "consistent") {
        preview.blocker = Some("请先核对原档案所在的存储位置".into());
    }
    Ok(Some(preview))
}

fn restrict_browser(row: &mut Row, s: &Snapshot, rebuild: bool) {
    if rebuild && browser::is_kind(&row.kind) {
        row.actions.clear();
    } else if row.state != "consistent" && held_browser_head(s, row) {
        // 重建后只允许手动补还原剩余可信头，新档案中的空值不是删除回执。
        row.actions.retain(|action| *action == "restore" && row.needs_configuration.is_empty());
        row.reason.get_or_insert_with(|| browser::HELD_REASON.into());
    }
}

fn held_browser_head(snapshot: &Snapshot, row: &Row) -> bool {
    row.source == "trusted"
        && row.actual.is_none()
        && snapshot
            .held_browser_heads
            .iter()
            .any(|(kind, key, generation)| (kind, key, *generation) == (&row.kind, &row.key, row.generation))
}
// 来源参与稳定 ID，因此同一键的可信头与替代候选可以独立选择。
pub(super) fn id(k: &str, key: &str, source: &str) -> String {
    objects::digest(&serde_json::to_vec(&(k, key, source)).expect("字符串可编码"))
}
