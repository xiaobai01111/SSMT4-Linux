//! 计划前态绑定可信头、现场见证和业务域的版本凭据。
use super::*;
use configuration::full_backup;
use serde::{Deserialize, Serialize};
#[cfg(test)]
mod tests;
mod wire;

/// 同时绑定当前源和候选头；两侧只要有一侧改变，用户的确认即过期。
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(in crate::server::metadata::plan) struct Source {
    value: Option<String>,
    /// 损坏文件没有业务值时，原件摘要仍可辨别它是否被第三方更换。
    pub witness: Option<String>,
    /// “不能读取”不是删除；失败原因也属于用户看到并确认的现场。
    reason: Option<String>,
    pub(super) head: Option<String>,
    /// 即使两次业务保存恰好得到相同内容，也不能跨越中间代次。
    pub(super) generation: i64,
    // 业务回执绑定整组成员，不编码页面所见的状态文案。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_group: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) receipt_database: Option<(u64, u64)>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    // 只有配置发布器可以写此字段；旧宿主不能解释保全阶段时必须拒绝执行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_stage: Option<configuration::Ticket>,
    // 资源文件发布凭据与前态相邻，便于续作核对而不承认未知中间态。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource_stage: Option<resources::Ticket>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) previous: Option<Previous>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) database: Option<Database>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) full_backup: Option<FullBackup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) portable: Option<portable::Binding>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
// 完整文件授权额外绑定投影摘要；不能降级成字段合并。
pub(super) struct FullBackup {
    pub(super) binding: full_backup::Binding,
    pub(super) target: Option<String>,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
// 上一代必须绑定报告和坏掉的当前头，不能跳过更新的失效证据。
pub(super) struct Previous {
    report: String,
    pub(super) target: String,
    pub(super) fault: String,
    pub(super) witness: String,
}

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Database {
    // 缺失身份只属于兼容替换的前态，不能授权合并到任意健康数据库。
    pub(super) file: Option<(u64, u64)>,
    // 设备和 inode 可能被回收；创建时间让同一身份的复用失效。
    pub(super) birth: Option<(i64, u32)>,
    pub(super) head: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    // 只有与业务值同一事务提交的私有令牌才证明写入属于本计划。
    pub(super) commit: Option<String>,
}

// 旧计划只可取消；已开始写入的计划不能在恢复中取得新的前态授权。
pub(in crate::server::metadata) fn unbound_source(db: &Connection) -> io::Result<bool> {
    let replacement = rebuild_id(db)?.is_some() || database_stage(db)?.is_some();
    let mut query = db.prepare("SELECT kind,source,action FROM steps").map_err(sql)?;
    let mut rows = query.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        if needs_binding(row, replacement)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn needs_binding(row: &rusqlite::Row<'_>, replacement: bool) -> io::Result<bool> {
    let kind = row.get_ref(0).map_err(sql)?.as_str().map_err(io::Error::other)?;
    let config = configuration::is_kind(kind);
    if !config && (replacement || !business_db::is_kind(kind)) {
        return Ok(false);
    }
    let encoded: Option<String> = row.get(1).map_err(sql)?;
    // 损坏或旧版的证据不是读取失败；仍要识别动作列的索引错误。
    let source = encoded.as_deref().and_then(|text| Source::from_json(text).ok());
    let accept = row.get_ref(2).map_err(sql)?.as_str().map_err(io::Error::other)? == "accept";
    Ok(!source.is_some_and(|source| source.bound(config, accept)))
}

impl Source {
    pub(super) fn config_bound(&self) -> bool {
        self.witness.as_deref().is_some_and(|s| s.starts_with("cfg1:"))
    }
    pub fn bind_database(&mut self, snapshot: &Snapshot, head: &Row, commit: Option<&str>) {
        self.database = Some(Database {
            file: snapshot.database_file,
            birth: snapshot.database_birth,
            head: head.trusted.clone(),
            commit: commit.map(str::to_owned),
        });
    }
    pub fn database_file(&self) -> Option<(u64, u64)> {
        self.database.as_ref().map_or(self.receipt_database, |db| db.file)
    }
    pub fn commit_token(&self) -> Option<&str> {
        self.database.as_ref()?.commit.as_deref()
    }
    pub(super) fn database_bound(&self, accept: bool) -> bool {
        self.database.is_some() || accept && self.legacy_receipt_bound()
    }

    fn bound(&self, config: bool, accept: bool) -> bool {
        if config { self.config_bound() } else { self.database_bound(accept) }
    }

    // 兼容旧接受步骤仍须同时具备组身份和数据库身份。
    fn legacy_receipt_bound(&self) -> bool {
        self.receipt_group.is_some() && self.receipt_database.is_some() && self.previous.is_none()
    }
    // 普通独立候选不在此读取索引；业务/资源可信头要求精确版本与代次。
    pub fn check_head(&self, db: &Connection, (kind, key): (&str, &str), trusted: bool) -> io::Result<()> {
        let head = if let Some(database) = &self.database {
            &database.head
        } else if self.full_backup.is_some()
            || self.portable.is_some()
            || trusted && (business_db::is_kind(kind) || resources::is_kind(kind))
        {
            &self.head
        } else {
            return Ok(());
        };
        self.check_exact_head(db, (kind, key), head)
    }

    fn check_exact_head(&self, db: &Connection, (kind, key): (&str, &str), head: &Option<String>) -> io::Result<()> {
        // 未建立的头只允许零代次和空摘要，不能当作已确认删除的可信代次。
        let found = db
            .query_row("SELECT format,generation,current FROM heads WHERE kind=? AND key=?", [kind, key], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, Option<String>>(2)?))
            })
            .optional()
            .map_err(sql)?;
        let matches = match found.as_ref() {
            None => self.generation == 0 && head.is_none(),
            Some((format, generation, current)) => *format == 1 && *generation > 0 && *generation == self.generation && current == head,
        };
        matches.then_some(()).ok_or_else(stale)
    }
    pub fn from(row: &Row) -> Self {
        Self::capture(row, row.receipt_group.clone())
    }

    // 整文件候选的摘要不是稳定头；从同业务键的可信行取前态。
    pub fn from_full_backup(rows: &[Row], row: &Row, candidate: &full_backup::Candidate) -> io::Result<Self> {
        let current = rows.iter().find(|r| r.kind == row.kind && r.key == row.key && r.source == "trusted").ok_or_else(stale)?;
        let mut source = Self::from(current);
        source.full_backup = Some(FullBackup { binding: candidate.binding.clone(), target: row.trusted.clone() });
        Ok(source)
    }

    pub fn full_backup(&self) -> Option<&full_backup::Binding> {
        self.full_backup.as_ref().map(|backup| &backup.binding)
    }

    pub fn portable(&self) -> Option<&portable::Binding> {
        self.portable.as_ref()
    }

    pub fn bind_portable(&mut self, binding: portable::Binding) {
        self.portable = Some(binding);
    }

    pub fn trusted(&self) -> Option<&str> {
        self.head.as_deref()
    }

    pub(super) fn explicit_config(&self) -> bool {
        self.full_backup.is_some() || self.portable.is_some()
    }
    // 绑定经过报告展示的上一代，同时复用当前坏头的现场见证。
    pub fn from_previous(report: &str, rows: &[Row], row: &Row) -> io::Result<Self> {
        let current = rows
            .iter()
            .find(|r| r.kind == row.kind && r.key == row.key && r.source == "trusted" && r.damaged && r.receipt_group.is_none())
            .ok_or_else(stale)?;
        if row.id != scan::id(&row.kind, &row.key, "previous")
            || row.generation != current.generation
            || row.actual != current.actual
            || row.receipt_group.is_some()
        {
            return Err(stale());
        }
        let mut source = Self::from(current);
        source.previous = Some(Previous {
            report: report.to_owned(),
            target: row.trusted.clone().ok_or_else(stale)?,
            fault: row.latest_fault.clone().ok_or_else(stale)?,
            witness: row.witness.clone().ok_or_else(stale)?,
        });
        Ok(source)
    }

    pub fn previous_witness(&self) -> Option<&str> {
        self.portable.as_ref().map(|p| p.original.as_str()).or_else(|| self.previous.as_ref().map(|p| p.witness.as_str()))
    }

    // 此处即使只做预检，也会核对原件损坏见证和新旧代次。
    pub fn previous_value(
        &self,
        db: &Connection,
        objects: &witness::ObjectDirectory,
        (kind, key): (&str, &str),
    ) -> io::Result<Option<Value>> {
        let Some(previous) = &self.previous else { return Ok(None) };
        let latest = self.head.as_deref().ok_or_else(stale)?;
        let supported = configuration::is_kind(kind) && self.config_bound() && self.database.is_none()
            || kind == personal::PROFILE && self.database_file().is_some() && self.commit_token().is_some();
        if !supported || self.generation < 2 || latest == previous.target.as_str() {
            return Err(stale());
        }
        // 撤回到上一代不允许结算并行的业务回执。
        const MATCH: &str = "SELECT EXISTS(SELECT 1 FROM heads WHERE kind=?1 AND key=?2 AND format=1
            AND generation=?3 AND current=?4 AND previous=?5
            AND NOT EXISTS(SELECT 1 FROM receipts WHERE kind=?1 AND key=?2))";
        let matched: bool = db.query_row(MATCH, params![kind, key, self.generation, latest, previous.target], |r| r.get(0)).map_err(sql)?;
        if !matched || !objects::fault_witness(db, objects, latest).is_ok_and(|fault| fault == previous.fault) {
            return Err(stale());
        }
        let target = objects::complete(db, objects, &previous.target).map_err(|_| stale())?;
        // 上一代的删除凭据不是可供回退的业务内容。
        if target["deleted"] == true {
            return Err(stale());
        }
        Ok(Some(target))
    }

    // 从同一行复制源和可信证据，调用者显式决定是否保留回执身份。
    fn capture(row: &Row, receipt_group: Option<String>) -> Self {
        let mut source = Self::observed(row.actual.clone(), row.witness.clone(), (row.trusted.clone(), row.generation));
        source.reason = row.reason.clone();
        source.receipt_group = receipt_group;
        source.receipt_database = row.receipt_database;
        source
    }

    // 直接构造的前态不能继承未确认的发布凭据。
    pub fn observed(value: Option<String>, witness: Option<String>, (head, generation): (Option<String>, i64)) -> Self {
        Self {
            value,
            witness,
            reason: None,
            head,
            generation,
            receipt_group: None,
            receipt_database: None,
            keep: false,
            previous: None,
            config_stage: None,
            resource_stage: None,
            database: None,
            full_backup: None,
            portable: None,
        }
    }
    pub fn layout(report: &Report) -> Option<Self> {
        Self::layout_rows(&report.rows)
    }

    pub fn layout_rows(rows: &[Row]) -> Option<Self> {
        // 仅绑定决定本批目标的活动布局，不把无关 origin 的变化绑定到原生选择。
        rows.iter().find(|r| r.kind == "layout" && r.key == "active" && r.source == "trusted").map(|row| Self::capture(row, None))
    }
    pub fn check_layout(db: &Connection, report: &Report) -> io::Result<()> {
        if state::<Option<Self>>(db, "planLayout")?.flatten() != Self::layout(report) {
            // 布局是目标授权的一部分，不能续用另一卷上恰好相同的业务值。
            return Err(stale());
        }
        Ok(())
    }

    // 手工文件恢复要求活动布局与提交的布局一致，而不仅是目录仍存在。
    pub fn check_backup_layout(&self, db: &Connection) -> io::Result<()> {
        let active = crate::server::filesystem::locations::capture_active().map_err(|_| stale())?;
        if self.value.is_none() || self.value != self.head || self.value != receipts::fingerprint(active.as_ref())? {
            return Err(stale());
        }
        self.check_exact_head(db, ("layout", "active"), &self.head)?;
        check_receipts(db, [(("layout", "active"), None), ((configuration::HOME, configuration::HOME_KEY), None)], false)
    }

    pub fn check_stored_backup_layout(db: &Connection) -> io::Result<()> {
        state::<Option<Self>>(db, "planLayout")?.flatten().ok_or_else(stale)?.check_backup_layout(db)
    }
    pub fn can_keep(row: &Row) -> bool {
        row.source == "trusted" && row.receipt_group.is_some() && row.receipt_state == Some(groups::CONFLICT) && Self::keep_value(row)
    }
    pub(super) fn keep_value(row: &Row) -> bool {
        row.state == "consistent" && row.reason.is_none() && !row.damaged
    }
    pub(super) fn matches(&self, row: &Row) -> bool {
        self.value == row.actual
            && self.witness == row.witness
            && self.reason == row.reason
            && self.head == row.trusted
            && self.generation == row.generation
            && self.receipt_group == row.receipt_group
            && self.receipt_database == row.receipt_database
    }
}
