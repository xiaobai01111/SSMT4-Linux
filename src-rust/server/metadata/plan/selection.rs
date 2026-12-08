//! 先核对整批选择，再把候选写入对象库。无效的后一个选择不能留下前项的孤立文件。
//! 页面不传载荷、文件名或代次；这些全部由同一只读报告解析。
use super::*;
use configuration::full_backup;
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::server::metadata) struct Selection {
    /// 报告失效时一项也不挑选，避免混用两次现场的候选。
    report_id: String,
    items: Vec<Choice>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(in crate::server::metadata) struct Confirmation {
    report_id: String,
    items: Vec<String>,
}

impl Confirmation {
    // 先核对预览，再从这一轮宿主返回的可用项中解析选择，不能混用两个报告的授权。
    fn preview<'a, T>(&self, id: &str, candidate: Option<&'a T>, blocker: impl FnOnce(&'a T) -> Option<&'a str>) -> io::Result<&'a T> {
        if self.report_id != id {
            return Err(stale());
        }
        let preview = candidate.ok_or_else(|| invalid("此操作没有可确认的重建预览"))?;
        if let Some(reason) = blocker(preview) {
            return Err(invalid(reason));
        }
        Ok(preview)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Choice {
    id: String,
    action: String,
}

/// 已通过宿主授权的候选，引用报告这一代的行而不是复制业务数据。
struct Selected<'a> {
    row: &'a Row,
    action: &'a str,
    source: Source,
}
impl Selection {
    fn resolve<'a>(
        &'a self,
        report_id: &str,
        rows: &'a [Row],
        candidate: Option<&full_backup::Candidate>,
    ) -> io::Result<Vec<Selected<'a>>> {
        let mut seen = BTreeSet::new();
        let mut items = Vec::with_capacity(self.items.len());
        for choice in &self.items {
            let row = rows.iter().find(|r| r.id == choice.id).ok_or_else(|| invalid("未知报告项"))?;
            // 同一业务键的可信头、历史和 .bak 来源不能同时发布。
            if !row.actions.contains(&choice.action.as_str()) || !seen.insert((&row.kind, &row.key)) {
                return Err(invalid("方向不可用或重复选择"));
            }
            let source = choice.bind_source((report_id, rows), row, candidate)?;
            items.push(Selected { row, action: &choice.action, source });
        }
        require_isolated(&items)?;
        Ok(items)
    }
}

impl Choice {
    fn bind_source(&self, (report_id, rows): (&str, &[Row]), row: &Row, candidate: Option<&full_backup::Candidate>) -> io::Result<Source> {
        let mut source = self.source_for((report_id, rows), row, candidate)?;
        source.keep = self.action == "keep";
        Ok(source)
    }

    fn source_for(&self, (report_id, rows): (&str, &[Row]), row: &Row, candidate: Option<&full_backup::Candidate>) -> io::Result<Source> {
        match row.source {
            "previous" => self.previous_source(report_id, rows, row),
            full_backup::SOURCE => Source::from_full_backup(rows, row, candidate.ok_or_else(stale)?),
            _ => Ok(Source::from(row)),
        }
    }

    fn previous_source(&self, report_id: &str, rows: &[Row], row: &Row) -> io::Result<Source> {
        if self.action != "restore" {
            return Err(stale());
        }
        Source::from_previous(report_id, rows, row)
    }
}

fn require_isolated(items: &[Selected<'_>]) -> io::Result<()> {
    if items.len() <= 1 {
        return Ok(());
    }
    // 布局决定其他项目写往哪一卷；切换后必须重新检查新位置的数据。
    if items.iter().any(|s| s.row.kind == "layout") {
        return Err(invalid("存储布局须单独还原，再核对新位置的数据"));
    }
    if items.iter().any(|s| s.row.source == full_backup::SOURCE) {
        return Err(invalid("全局配置文件须单独还原"));
    }
    Ok(())
}

/// 对象文件和 SQLite 指针受同一对象锁保护，提交前不能解除引用。
struct Journal<'a> {
    tx: rusqlite::Transaction<'a>,
    objects: &'a witness::ObjectDirectory,
}
impl Journal<'_> {
    fn check_receipts(&self, selected: &[Selected<'_>], rebuilding: bool) -> io::Result<()> {
        let selected_groups = selected.iter().map(|s| ((s.row.kind.as_str(), s.row.key.as_str()), s.row.receipt_group.as_deref()));
        check_receipts(&self.tx, selected_groups, rebuilding)?;
        for Selected { row, action, source } in selected {
            if (*action == "keep" && !Source::can_keep(row))
                || (row.receipt_group.is_some()
                    && (row.source != "trusted" || row.receipt_state != Some(groups::CONFLICT) || !row.actions.contains(action)))
            {
                return Err(stale());
            }
            source.check_head(&self.tx, (&row.kind, &row.key), row.source == "trusted")?;
            source.previous_value(&self.tx, self.objects, (&row.kind, &row.key))?;
        }
        Ok(())
    }
    fn target(&self, selected: &Selected, snapshot: &mut Snapshot) -> io::Result<Option<String>> {
        let row = selected.row;
        match (selected.action, row.source) {
            // 保持和可信候选只引用已验证的对象，不重新编码原件。
            ("keep", _) | ("restore", "trusted" | "previous") => Ok(row.trusted.clone()),
            // 宿主提供新结构，不复制不兼容库的 DDL 或迁移历史。
            ("rebuild", _) => objects::store_document(&self.tx, self.objects, &business_db::schema_value()).map(Some),
            (_, full_backup::SOURCE) => self.backup_target(snapshot),
            _ => self.captured_target(row, snapshot),
        }
    }

    fn backup_target(&self, snapshot: &Snapshot) -> io::Result<Option<String>> {
        let candidate = snapshot.full_global_backup.as_ref().ok_or_else(stale)?;
        candidate.projection.as_ref().map(|value| objects::store_document(&self.tx, self.objects, value)).transpose()
    }

    fn captured_target(&self, row: &Row, snapshot: &mut Snapshot) -> io::Result<Option<String>> {
        // accept 缺失项是用户确认的删除；只有所选报告行允许这个方向时才会进入这里。
        let items = if row.source == "backup" { &snapshot.backups } else { &snapshot.items };
        let Some(current) = items.iter().find(|i| i.kind == row.kind && i.key == row.key) else {
            return Ok(None);
        };
        // 安装原件按登记的摘要流式导入，先确认字节再登记引用它们的逻辑对象。
        scan::import_blobs((&self.tx, self.objects), &mut snapshot.blobs, &current.value)?;
        let digest = objects::store_document(&self.tx, self.objects, &current.value)?;
        Ok(Some(digest))
    }
    fn append(&self, entry: (usize, &Selected), snapshot: &mut Snapshot) -> io::Result<()> {
        let (index, selected) = entry;
        let row = selected.row;
        let ordinal = i64::try_from(index).map_err(io::Error::other)?;
        let source = &selected.source;
        // 保持是接受型步骤，不进入业务写入路径。
        let action = if source.keep { "accept" } else { selected.action };
        let target = self.target(selected, snapshot)?;
        let queued = QueuedStep { id: &row.id, key: (&row.kind, &row.key), action, source, target: target.as_deref() };
        insert_step(&self.tx, ordinal, queued)
    }
}

// 一行同时登记目标摘要和它的选择前态；不会把编辑前的索引键留在业务载荷中。
pub(super) struct QueuedStep<'a> {
    pub id: &'a str,
    pub key: (&'a str, &'a str),
    pub action: &'a str,
    pub source: &'a Source,
    pub target: Option<&'a str>,
}

pub(super) fn insert_step(db: &Connection, ordinal: i64, step: QueuedStep<'_>) -> io::Result<()> {
    let QueuedStep { id, key: (kind, key), action, source, target } = step;
    // 回执绑定两端的代次。页面传来的 ID 不是以后读取原件的路径。
    const INSERT: &str = "INSERT INTO steps(ordinal,id,kind,key,action,source,target) VALUES(?,?,?,?,?,?,?)";
    let args = params![ordinal, id, kind, key, action, source.to_json()?, target];
    let inserted = db.execute(INSERT, args).map_err(sql)?;
    if inserted != 1 {
        return Err(invalid("选择未写入恢复计划"));
    }
    Ok(())
}

pub(in crate::server::metadata) fn select(store: &mut Store, mut report: Report, req: Selection) -> io::Result<()> {
    if req.report_id != report.id {
        return Err(stale());
    }
    if req.items.is_empty() {
        return Err(invalid("尚未选择项目"));
    }
    // 业务源的读取已在取得对象锁之前完成，避免索引事务反向等待业务锁。
    let layout = Source::layout(&report);
    let mut selected = req.resolve(&report.id, &report.rows, report.snapshot.full_global_backup.as_ref())?;
    let _config_lock = lock_full_backup(&selected)?;
    bind_database_sources(&mut selected, &report)?;
    persist(store, (&mut report.snapshot, selected), (layout, None))
}

// 普通逐项选择不申请整文件恢复的读锁。
fn lock_full_backup(selected: &[Selected<'_>]) -> io::Result<Option<File>> {
    // 确认文件及其备份后继续持读锁，直到选择在索引中提交。
    let Some(binding) = selected.iter().find_map(|s| s.source.full_backup()) else { return Ok(None) };
    let root = crate::server::filesystem::UserDirs::current()?.open_config_root()?;
    configuration::try_read_lock(&root).map_err(|_| stale())?;
    binding.verify(&root)?;
    Ok(Some(root))
}

fn bind_database_sources(selected: &mut [Selected<'_>], report: &Report) -> io::Result<()> {
    let file = report.snapshot.database_file;
    // 全批的旧库写入共用凭据；接受和保持只核对已存在的业务行。
    let commit = (file.is_some() && selected.iter().any(|s| business_db::is_kind(&s.row.kind) && s.writes_source()))
        .then(|| uuid::Uuid::new_v4().simple().to_string());
    for item in selected.iter_mut().filter(|s| business_db::is_kind(&s.row.kind)) {
        let row = item.row;
        let head = report.rows.iter().find(|r| r.kind == row.kind && r.key == row.key && r.source == "trusted").ok_or_else(stale)?;
        let proof = if item.writes_source() { commit.as_deref() } else { None };
        item.source.bind_database(&report.snapshot, head, proof);
    }
    Ok(())
}

impl Selected<'_> {
    fn writes_source(&self) -> bool {
        !matches!(self.action, "accept" | "keep")
    }
}

pub(in crate::server::metadata) fn rebuild(store: &mut Store, mut report: Report, req: Confirmation) -> io::Result<()> {
    let authorization = req.database_rebuild((&report.id, report.rebuild.as_ref()), &report.rows)?;
    persist(store, (&mut report.snapshot, authorization.selected), (authorization.layout, Some(authorization.receipt)))
}

struct DatabaseSelection<'a> {
    selected: Vec<Selected<'a>>,
    layout: Option<Source>,
    // 提交时仍引用原预览的指纹，不用重新拼装的报告替代确认来源。
    receipt: (&'a str, rebuild::ReceiptScope),
}

impl Confirmation {
    fn database_rebuild<'a>(
        &self,
        (id, preview): (&str, Option<&'a rebuild::Preview>),
        rows: &'a [Row],
    ) -> io::Result<DatabaseSelection<'a>> {
        let preview = self.preview(id, preview, |p| p.blocker.as_deref())?;
        // 结构由宿主隐含；用户只授权预览中明确选中的业务键。
        let layout = Source::layout_rows(rows);
        let selected = preview
            .choices(rows, self.items.iter().map(String::as_str))?
            .into_iter()
            .map(|(row, action)| Selected { row, action, source: Source::from(row) })
            .collect();
        let scope = preview.receipt_scope(self.items.iter().map(String::as_str))?;
        // 回执范围使用确认清单序号，不能因跳过不可用业务项而重新编号。
        Ok(DatabaseSelection { selected, layout, receipt: (&preview.source_fingerprint, scope) })
    }
}

pub(in crate::server::metadata) fn rebuild_profile(store: &mut Store, report: Report, req: Confirmation) -> io::Result<()> {
    let preview = req.preview(&report.id, report.browser_profile_rebuild.as_ref(), |p| p.blocker.as_deref())?;
    let plan = preview.confirm(req.items)?;
    // 排队不改档案和绑定；独占启动须复核同一现场与所选 ID。
    let tx = begin(&mut store.db)?;
    save(&tx, browser::PROFILE_PLAN, plan)?;
    save(&tx, "planLayout", Source::layout(&report))?;
    let committed = tx.commit();
    committed.map_err(sql)
}

pub(super) fn begin(db: &mut Connection) -> io::Result<rusqlite::Transaction<'_>> {
    // 在检查是否存在旧计划前取得写事务，不能让并发确认都通过空队列检查。
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    if pending(&tx)? {
        return Err(invalid("已有待办，请先取消或完成"));
    }
    // 此时只可能剩下退休的旧步骤。解除待办引用，不回收其历史对象。
    let cleared = tx.execute("DELETE FROM steps", []);
    cleared.map_err(sql)?;
    super::progress::clear(&tx)?;
    Ok(tx)
}

fn persist(
    store: &mut Store,
    (snapshot, selected): (&mut Snapshot, Vec<Selected<'_>>),
    (layout, rebuild): (Option<Source>, Option<(&str, rebuild::ReceiptScope)>),
) -> io::Result<()> {
    store.with_objects(|s| {
        // 在同一事务内钉住候选对象与计划；失败后没有部分生效的选择。
        let tx = begin(&mut s.db)?;
        let journal = Journal { tx, objects: &s.objects };
        journal.queue((snapshot, &selected), (layout, rebuild))
    })
}

impl Journal<'_> {
    fn queue(
        self,
        (snapshot, selected): (&mut Snapshot, &[Selected<'_>]),
        (layout, rebuild): (Option<Source>, Option<(&str, rebuild::ReceiptScope)>),
    ) -> io::Result<()> {
        // 所有回执与布局绑定通过后才为选择登记候选对象。
        self.check_receipts(selected, rebuild.is_some())?;
        if selected.iter().any(|s| s.source.full_backup().is_some()) {
            layout.as_ref().ok_or_else(stale)?.check_backup_layout(&self.tx)?;
        }
        selected.iter().enumerate().try_for_each(|entry| self.append(entry, snapshot))?;
        if let Some((fingerprint, scope)) = rebuild {
            // 回执序号和源指纹随用户确认一次保存，不从发布后的库推导。
            save(&self.tx, "rebuildPreview", fingerprint)?;
            save(&self.tx, rebuild::RECEIPT_SCOPE, scope)?;
        }
        save(&self.tx, "planLayout", layout)?;
        save(&self.tx, "publishing", false)?;
        let committed = self.tx.commit();
        committed.map_err(sql)
    }
}
