//! 待办生命周期由固定索引负责；源文件和业务库由各自的发布器验证与提交。
//! 在线阶段只写选择；只有持独占布局租约的原生调用者可以进入发布阶段。
mod publication;
mod selection;
mod step;
use super::{
    fixed::Store,
    scan::{Report, Row, save, state},
    *,
};
use publication::Targets;
use rusqlite::{Connection, TransactionBehavior, params};
pub(super) use selection::{rebuild, select};
use step::{Source, Step};

/// 桌面端按稳定错误码提示重新检查，不依赖系统语言或错误文字。
fn stale() -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_REPORT_STALE", "报告已过期，请重新校验并选择"))
}
pub(super) fn pending(db: &Connection) -> io::Result<bool> {
    db.query_row("SELECT EXISTS(SELECT 1 FROM steps)", [], crate::server::database::first_column).map_err(sql)
}
/// 以业务源重新投影，不使用保存于状态页的上一次回执作为证明。
fn inspect(store: &Store) -> io::Result<Report> {
    scan::build(store, scan::capture()?)
}

/// 正在发布的跨卷批次不能取消。只解除尚未开始的选择对候选内容的引用。
pub(super) fn cancel(store: &mut Store) -> io::Result<()> {
    store.with_objects(|s| {
        let tx = s.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        if state::<bool>(&tx, "publishing")?.unwrap_or(false) {
            return Err(invalid("批次已开始发布，请复核并继续；不能撤销已发布的原件"));
        }
        let retired = remove_choices(&tx)?;
        tx.execute("DELETE FROM state WHERE name='rebuildPreview'", []).map_err(sql)?;
        // 执行删除并提交后才交还内容所有权，不让回收走在索引前面。
        let committed = tx.commit();
        committed.map_err(sql)?;
        release(s, retired)
    })
}
fn remove_choices(tx: &Connection) -> io::Result<Vec<String>> {
    const RETIRE: &str = "DELETE FROM steps RETURNING target";
    let mut deleted = tx.prepare(RETIRE).map_err(sql)?;
    let rows = deleted.query_map([], crate::server::database::first_column::<Option<String>>).map_err(sql)?;
    // NULL 是删除凭据，本身没有对象文件需要回收。
    rows.filter_map(Result::transpose).collect::<rusqlite::Result<_>>().map_err(sql)
}
/// 释放的只是计划引用；上一版、原件和档案仍引用的摘要由对象库保留。
fn release(store: &mut Store, ids: Vec<String>) -> io::Result<()> {
    ids.iter().try_for_each(|id| objects::release(store, id))
}

/// 全部回读成功后以一个事务切换可信头。失败的批次继续保留其每一步进度。
fn finish(store: &mut Store, batch: Vec<Step>) -> io::Result<()> {
    let verified = inspect(store)?;
    if !batch.iter().all(|s| s.reached(&verified)) {
        return Err(invalid("批次最终校验失败；保留待办与原件"));
    }
    store.with_objects(|s| {
        let tx = s.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        complete_receipts(&tx)?;
        let mut retired = Vec::new();
        for step in &batch {
            retired.extend(advance(&tx, step)?);
        }
        // 拒绝丢失的步骤；这里提交的是刚刚在现场逐一验证过的整批。
        let removed = tx.execute("DELETE FROM steps", []).map_err(sql)?;
        if removed != batch.len() {
            return Err(stale());
        }
        save(&tx, "publishing", false)?;
        if rebuild_id(&tx)?.is_some() {
            align_archive((&tx, &s.objects), &verified, &mut retired)?;
            // 只有暂存与活动库都已回读，才在同一事务内签发成功时间。
            let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?;
            save(&tx, "rebuiltAt", u64::try_from(elapsed.as_millis()).map_err(io::Error::other)?)?;
        }
        let cleanup = tx.execute("DELETE FROM state WHERE name IN ('databaseStage','planLayout','rebuildPreview')", []);
        cleanup.map_err(sql)?;
        let committed = tx.commit();
        committed.map_err(sql)?;
        release(s, retired)
    })
}

fn complete_receipts(db: &Connection) -> io::Result<()> {
    // 人工决定可废弃整组未决回执，但不能连带移除其他未选键的回执。
    const PARTIAL: &str = "SELECT EXISTS(
        SELECT 1 FROM receipts AS other
        WHERE NOT EXISTS (SELECT 1 FROM steps WHERE (kind,key)=(other.kind,other.key))
          AND EXISTS (SELECT 1 FROM receipts AS member JOIN steps USING(kind,key) WHERE member.id=other.id)
    )";
    if db.query_row(PARTIAL, [], crate::server::database::first_column).map_err(sql)? {
        return Err(invalid("必须一起选择未决业务回执的所有成员，才能发布恢复计划"));
    }
    Ok(())
}

fn advance(tx: &Connection, step: &Step) -> io::Result<Option<String>> {
    // 过期的未决业务回执不能在本次人工决定之后反过来确认旧版本。
    let discard = tx.execute(
        "DELETE FROM receipts WHERE id IN (SELECT id FROM receipts WHERE kind=? AND key=?)",
        params![step.item.kind, step.item.key],
    );
    discard.map_err(sql)?;
    receipts::advance(tx, (&step.item.kind, &step.item.key), step.target.as_deref())
}

fn align_archive((tx, dir): (&Connection, &File), report: &Report, retired: &mut Vec<String>) -> io::Result<()> {
    let values: std::collections::BTreeMap<_, _> =
        report.snapshot.items.iter().filter(|i| history::is_kind(&i.kind)).map(|i| ((i.kind.as_str(), i.key.as_str()), &i.value)).collect();
    for row in report.rows.iter().filter(|r| history::is_kind(&r.kind) && r.actual != r.trusted) {
        let key = (row.kind.as_str(), row.key.as_str());
        // 只调整恢复库中活动读数的指针。原卷无此行时仍保留所有历史归档。
        let target = values.get(&key).map(|v| objects::store_document(tx, dir, v)).transpose()?;
        retired.extend(archive_head(tx, row, target.as_deref())?);
    }
    Ok(())
}

fn archive_head(tx: &Connection, row: &Row, target: Option<&str>) -> io::Result<Option<String>> {
    let key = (row.kind.as_str(), row.key.as_str());
    // 只归档新增的原库记录；对已有档案，不把新库空值或默认值记成用户操作。
    match (row.generation, target) {
        (0, Some(digest)) => receipts::advance(tx, key, Some(digest)),
        (_, actual) => receipts::point(tx, key, actual),
    }
}

fn rebuild_id(db: &Connection) -> io::Result<Option<String>> {
    Ok(state::<Option<String>>(db, "rebuildPreview")?.flatten())
}

fn check_rebuild(report: &Report, expected: Option<&str>) -> io::Result<()> {
    if let Some(expected) = expected {
        let actual = report.rebuild.as_ref().filter(|p| p.blocker.is_none());
        if !actual.is_some_and(|p| p.fingerprint == expected) {
            return Err(stale());
        }
    }
    Ok(())
}

/// 没有待办时可以重复运行。存在待办时不得借初始化器创建默认业务数据。
pub(super) fn apply(store: &mut Store, report: &Report) -> io::Result<()> {
    let batch = Step::load(store)?;
    if batch.is_empty() {
        return Ok(());
    }
    // 在续作替换库或写入任一业务源之前拒绝半组。
    complete_receipts(&store.db)?;
    let targets = Targets::locate(store, &batch, report)?;
    let resume = state::<bool>(&store.db, "publishing")?.unwrap_or(false);
    let rebuild = rebuild_id(&store.db)?;
    if !resume {
        check_rebuild(report, rebuild.as_deref())?;
    }
    let resumed = if resume { targets.resume_database(store, &batch, (report, rebuild.is_some()))? } else { None };
    let report = resumed.as_ref().unwrap_or(report);
    // 先预检整批，业务库内所有选择共用暂存或事务；其他域则逐步保全、写入和回读。
    let database = targets.preflight(&batch, (report, resume))?;
    targets.database(store, &batch, (database, resume, rebuild.as_deref()))?;
    // 整库已在同一候选上验证；只需下方最终回读，无须为每条记录重复扫描所有卷。
    if rebuild.is_none() {
        for step in &batch {
            targets.finish_step(store, step)?;
        }
    }
    finish(store, batch)
}
