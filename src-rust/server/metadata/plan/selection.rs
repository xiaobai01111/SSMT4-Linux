//! 先核对整批选择，再把候选写入对象库。无效的后一个选择不能留下前项的孤立文件。
//! 页面不传载荷、文件名或代次；这些全部由同一只读报告解析。
use super::*;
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
}
impl Selection {
    fn resolve<'a>(&'a self, rows: &'a [Row]) -> io::Result<Vec<Selected<'a>>> {
        let mut seen = BTreeSet::new();
        let mut items = Vec::with_capacity(self.items.len());
        for choice in &self.items {
            let row = rows.iter().find(|r| r.id == choice.id).ok_or_else(|| invalid("未知报告项"))?;
            // 同一个对象可能有可信头及 .bak 两行，两个来源不能同时发布。
            if !row.actions.contains(&choice.action.as_str()) || !seen.insert((&row.kind, &row.key)) {
                return Err(invalid("方向不可用或重复选择"));
            }
            items.push(Selected { row, action: &choice.action });
        }
        // 布局决定其他项目写往哪一卷。切换后必须重新检查，不能顺带还原该卷中的业务数据。
        if items.len() > 1 && items.iter().any(|s| s.row.kind == "layout") {
            return Err(invalid("存储布局须单独还原，再核对新位置的数据"));
        }
        Ok(items)
    }
}

/// 对象文件和 SQLite 指针受同一对象锁保护，提交前不能解除引用。
struct Journal<'a> {
    tx: rusqlite::Transaction<'a>,
    objects: &'a File,
}
impl Journal<'_> {
    fn target(&self, selected: &Selected, snapshot: &mut Snapshot) -> io::Result<Option<String>> {
        let row = selected.row;
        if selected.action == "rebuild" {
            // 新结构只来自当前程序，不从不兼容库继承 DDL 或伪造迁移历史。
            let digest = objects::store_document(&self.tx, self.objects, &business_db::schema_value())?;
            return Ok(Some(digest));
        }
        // 可信目标已入库，不需要再次解析或重新编码原件。
        if selected.action == "restore" && row.source == "trusted" {
            return Ok(row.trusted.clone());
        }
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
        let source = serde_json::to_string(&Source::from(row))?;
        let target = self.target(selected, snapshot)?;
        // 回执绑定两端的代次。页面传来的 ID 不是以后读取原件的路径。
        const INSERT: &str = "INSERT INTO steps(ordinal,id,kind,key,action,source,target) VALUES(?,?,?,?,?,?,?)";
        let args = params![ordinal, row.id, row.kind, row.key, selected.action, source, target];
        let inserted = self.tx.execute(INSERT, args).map_err(sql)?;
        if inserted != 1 {
            return Err(invalid("选择未写入恢复计划"));
        }
        Ok(())
    }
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
    let selected = req.resolve(&report.rows)?;
    persist(store, (&mut report.snapshot, selected), (layout, None))
}

pub(in crate::server::metadata) fn rebuild(store: &mut Store, mut report: Report, req: Confirmation) -> io::Result<()> {
    if req.report_id != report.id {
        return Err(stale());
    }
    let preview = report.rebuild.as_ref().ok_or_else(|| invalid("此数据库不需要重建"))?;
    if let Some(reason) = &preview.blocker {
        return Err(invalid(reason));
    }
    // 调用者只能确认整份预览；不能用普通逐项计划构造一份少了未结任务的选择。
    let layout = Source::layout(&report);
    let selected = preview.choices(&report.rows).map(|(row, action)| Selected { row, action }).collect();
    persist(store, (&mut report.snapshot, selected), (layout, Some(&preview.fingerprint)))
}

fn persist(
    store: &mut Store,
    (snapshot, selected): (&mut Snapshot, Vec<Selected<'_>>),
    (layout, rebuild): (Option<Source>, Option<&str>),
) -> io::Result<()> {
    store.with_objects(|s| {
        // 在同一事务内钉住候选对象与计划；失败后没有部分生效的选择。
        let tx = s.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        if pending(&tx)? {
            return Err(invalid("已有待办，请先取消或完成"));
        }
        let journal = Journal { tx, objects: &s.objects };
        selected.iter().enumerate().try_for_each(|entry| journal.append(entry, snapshot))?;
        save(&journal.tx, "rebuildPreview", rebuild)?;
        save(&journal.tx, "planLayout", layout)?;
        save(&journal.tx, "publishing", false)?;
        let committed = journal.tx.commit();
        committed.map_err(sql)
    })
}
