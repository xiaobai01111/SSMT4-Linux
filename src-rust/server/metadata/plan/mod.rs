//! 待办生命周期由固定索引负责；源文件和业务库由各自的发布器验证与提交。
//! 在线阶段只写选择；只有持独占布局租约的原生调用者可以进入发布阶段。
mod capacity;
pub(super) mod portable;
mod progress;
mod publication;
mod selection;
mod step;
use super::{
    fixed::Store,
    scan::{Report, Row, save, state},
    *,
};
pub(in crate::server::metadata) use capacity::{StageBudget, StageFiles};
pub(super) use progress::{Progress, progress};
pub(in crate::server::metadata) use progress::{ReadOnly, clear_blocker};
use publication::Targets;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
pub(super) use selection::{rebuild, rebuild_profile, select};
use std::collections::{BTreeMap, BTreeSet};
pub(super) use step::unbound_source;
use step::{Source, Step};

/// 桌面端按稳定错误码提示重新检查，不依赖系统语言或错误文字。
pub(super) fn stale() -> io::Error {
    io::Error::other(crate::UiIssue::new("METADATA_REPORT_STALE", "报告已过期，请重新校验并选择"))
}
pub(super) fn pending(db: &Connection) -> io::Result<bool> {
    // 浏览器整档案恢复没有普通步骤；仍阻止普通计划进入索引。
    if state::<browser::ProfilePlan>(db, browser::PROFILE_PLAN)?.is_some() {
        return Ok(true);
    }
    // 索引内可以保留退役类型；只有仍有执行器的步骤会阻塞新计划。
    let mut query = db.prepare("SELECT DISTINCT kind FROM steps").map_err(sql)?;
    let mut rows = query.query([]).map_err(sql)?;
    while let Some(row) = rows.next().map_err(sql)? {
        if !is_retired_kind(row.get_ref(0).map_err(sql)?.as_str().map_err(io::Error::other)?) {
            return Ok(true);
        }
    }
    Ok(false)
}
/// 以业务源重新投影，不使用保存于状态页的上一次回执作为证明。
// 发布前后均获取新的源检查，不把同一次扫描当作回写证明。
fn inspect(store: &Store) -> io::Result<Report> {
    scan::build(store, scan::capture()?)
}

/// 正在发布的跨卷批次不能取消。只解除尚未开始的选择对候选内容的引用。
pub(super) fn cancel(store: &mut Store) -> io::Result<()> {
    store.with_objects(|s| {
        let tx = s.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
        if browser::compensation_root(&tx)?.is_some() {
            return Err(browser::compensation_issue());
        }
        if state::<bool>(&tx, "publishing")?.unwrap_or(false) {
            return Err(invalid("批次已开始发布，请复核并继续；不能撤销已发布的原件"));
        }
        let retired = remove_choices(&tx)?;
        let cleared = tx.execute(
            "DELETE FROM state WHERE name IN ('rebuildPreview','planLayout',?1,?2)",
            [browser::PROFILE_PLAN, rebuild::RECEIPT_SCOPE],
        );
        cleared.map_err(sql)?;
        clear_blocker(&tx)?;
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
fn finish(store: &mut Store, batch: Vec<Step>, replacement: Option<(u64, u64)>) -> io::Result<()> {
    let verified = inspect(store)?;
    batch.iter().try_for_each(|step| step.require_readback(&verified, replacement))?;
    check_observed_receipts(&verified, &batch)?;
    store.with_objects(|store| {
        // 结算与回收共用对象锁，避免新写者在提交和清理之间取得这些候选。
        let retired = settle_batch(store, &batch, &verified)?;
        release(store, retired)
    })
}

fn settle_batch(store: &mut Store, batch: &[Step], verified: &Report) -> io::Result<Vec<String>> {
    let tx = store.db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    let rebuild = rebuild_id(&tx)?;
    check_receipts(&tx, batch.iter().map(Step::receipt), rebuild.is_some())?;
    // 整文件回执的最后一次布局核对也受可信头事务保护。
    if batch.iter().any(|step| step.before.full_backup().is_some()) {
        Source::check_layout(&tx, verified)?;
        Source::check_stored_backup_layout(&tx)?;
    }
    let mut retired = Vec::new();
    for step in batch {
        retired.extend(advance(&tx, &store.objects, step)?);
        release_step(&tx, step)?;
    }
    save(&tx, "publishing", false)?;
    let elapsed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(io::Error::other)?;
    let at = u64::try_from(elapsed.as_millis()).map_err(io::Error::other)?;
    if rebuild.is_some() {
        finish_database_receipt(&tx, (batch, verified), at)?;
    } else {
        progress::settle(&tx, batch, at)?;
    }
    // 只在回执已经写好时清理原计划证据；同一事务失败时全部保留。
    let cleanup_sql = "DELETE FROM state WHERE name IN ('databaseStage','planLayout','rebuildPreview',?1)";
    let cleanup = tx.execute(cleanup_sql, [rebuild::RECEIPT_SCOPE]);
    cleanup.map_err(sql)?;
    clear_blocker(&tx)?;
    let committed = tx.commit();
    committed.map_err(sql)?;
    Ok(retired)
}

fn finish_database_receipt(tx: &rusqlite::Transaction<'_>, (batch, verified): (&[Step], &Report), at: u64) -> io::Result<()> {
    use rebuild_receipt::{Domain, Item, Kind, Outcome};
    let Some(rebuild::ReceiptScope { selected, mut omitted }) = state(tx, rebuild::RECEIPT_SCOPE)? else {
        // 升级前的待办没有确认清单序号，不能替它补造逐项明细。
        return Domain::Database.settle(tx, at, None);
    };
    if selected.len() != batch.len() {
        return Err(invalid("数据库重建步骤与回执范围不一致"));
    }
    for (number, step) in selected.into_iter().zip(batch) {
        let outcome = if configuration_needed(step, verified) { Outcome::VerifiedPublicOnly } else { Outcome::Verified };
        omitted.push(Item { number, kind: Kind::from((&step.item.kind, &step.item.key))?, outcome });
    }
    // 结算顺序与确认清单一致，不使用索引中各域的写入次序。
    omitted.sort_unstable_by_key(|item| item.number);
    Domain::Database.settle(tx, at, Some(omitted))
}

fn configuration_needed(step: &Step, report: &Report) -> bool {
    // 公共投影已经回读；凭据只可能在原库中随原值保留，不由重建恢复。
    let values = [Some(&step.item.value), step.actual(report).map(|item| &item.value)];
    values.into_iter().flatten().any(|value| value["needsConfiguration"].as_array().is_some_and(|roles| !roles.is_empty()))
}

fn release_step(tx: &Connection, step: &Step) -> io::Result<()> {
    // 只解除已复核步骤的引用；升级前遗留的退休项不是本次发布的一部分。
    let removed = tx.execute("DELETE FROM steps WHERE id=?", [&step.id]).map_err(sql)?;
    if removed != 1 {
        return Err(stale());
    }
    Ok(())
}

fn check_receipts<'a>(
    db: &Connection,
    selected: impl IntoIterator<Item = ((&'a str, &'a str), Option<&'a str>)>,
    rebuilding: bool,
) -> io::Result<()> {
    let groups = scan::receipt_groups(db)?;
    if rebuilding && groups.keys().any(|(kind, _)| business_db::is_kind(kind)) {
        return Err(invalid(rebuild::RECEIPT_BLOCKER));
    }
    // 防止重复键改变已选回执的绑定；调用方顺序仍留在其计划步骤里。
    let mut expected = BTreeMap::new();
    for (key, group) in selected {
        if expected.insert(key, group).is_some() {
            return Err(stale());
        }
    }
    let (chosen, omitted) = receipt_coverage(&groups, &mut expected)?;
    if expected.values().any(Option::is_some) {
        return Err(stale());
    }
    if !chosen.is_disjoint(&omitted) {
        return Err(invalid("必须一起选择未决业务回执的所有受保护成员，才能发布恢复计划"));
    }
    Ok(())
}

type ReceiptSelections<'a> = BTreeMap<(&'a str, &'a str), Option<&'a str>>;

// 同一回执跨越多个业务键；判断遗漏必须按组而不是按单个摘要。
fn receipt_coverage<'a>(
    groups: &'a BTreeMap<(String, String), String>,
    expected: &mut ReceiptSelections<'a>,
) -> io::Result<(BTreeSet<&'a String>, BTreeSet<&'a String>)> {
    let (mut chosen, mut omitted) = (BTreeSet::new(), BTreeSet::new());
    for ((kind, key), group) in groups {
        let bound = expected.remove(&(kind.as_str(), key.as_str()));
        match bound {
            Some(Some(bound)) if bound == group.as_str() => {
                chosen.insert(group);
            }
            Some(_) => return Err(stale()),
            None => {
                omitted.insert(group);
            }
        }
    }
    Ok((chosen, omitted))
}

fn check_observed_receipts(report: &Report, batch: &[Step]) -> io::Result<()> {
    let mut selected = batch.iter().filter(|step| step.before.receipt_group.is_some());
    selected.all(|step| receipt_observed(report, step)).then_some(()).ok_or_else(stale)
}

fn receipt_observed(report: &Report, step: &Step) -> bool {
    // 写入可使整组重新同向，但缺少证据时不能用相同的回执标识代替观测。
    step.trusted(report).is_some_and(|row| {
        row.receipt_group == step.before.receipt_group && row.receipt_state.is_some_and(|state| state != groups::UNAVAILABLE)
    })
}

fn advance(tx: &Connection, objects: &witness::ObjectDirectory, step: &Step) -> io::Result<Option<String>> {
    let key = (step.item.kind.as_str(), step.item.key.as_str());
    step.check_head(tx)?;
    if step.before.portable().is_some() {
        portable::authorize(tx, objects, &step.before)?;
    }
    if step.before.previous_value(tx, objects, key)?.is_some() {
        // 留下损坏对象作为原始证据，不把它晋升为可还原代次或回收候选。
        let retained =
            tx.execute("INSERT OR IGNORE INTO originals SELECT kind,key,current FROM heads WHERE kind=?1 AND key=?2", [key.0, key.1]);
        retained.map_err(sql)?;
        let promoted = tx.execute(
            "UPDATE heads SET current=previous,previous=NULL,generation=generation+1,result='consistent' WHERE kind=?1 AND key=?2",
            [key.0, key.1],
        );
        promoted.map_err(sql)?;
        return Ok(None);
    }
    // 过期的未决业务回执不能在本次人工决定之后反过来确认旧版本。
    let discard = tx.execute("DELETE FROM receipts WHERE kind=? AND key=?", params![step.item.kind, step.item.key]);
    discard.map_err(sql)?;
    if step.before.keep {
        return Ok(None);
    }
    receipts::point(tx, key, step.target.as_deref())
}

fn rebuild_id(db: &Connection) -> io::Result<Option<String>> {
    Ok(state::<Option<String>>(db, "rebuildPreview")?.flatten())
}

fn database_stage(db: &Connection) -> io::Result<Option<String>> {
    Ok(state::<Option<String>>(db, "databaseStage")?.flatten())
}

fn database_commit(batch: &[Step], (resume, rebuild, staged): (bool, bool, bool)) -> io::Result<Option<&str>> {
    let mut commit = None;
    let mut database = false;
    for step in batch.iter().filter(|s| business_db::is_kind(&s.item.kind)) {
        database = true;
        check_database_step(step, (resume, rebuild || staged))?;
        let Some(token) = step.before.commit_token() else { continue };
        // 两个不同的私有凭据不能共同证明一个 SQLite 事务。
        if commit.is_some_and(|expected| expected != token) {
            return Err(stale());
        }
        commit = Some(token);
    }
    check_database_journal((resume, rebuild, staged), database)?;
    Ok(commit)
}

fn check_database_step(step: &Step, (resume, replacing): (bool, bool)) -> io::Result<()> {
    let file = step.before.database_file();
    if replacing {
        // 只有替换日志能改文件身份；不能借替换接管旧业务回执。
        return (file.is_none() && step.before.receipt_group.is_none()).then_some(()).ok_or_else(stale);
    }
    // 合并必须绑定原库；续作无身份的写入必须已经有替换日志。
    if !step.database_bound() || resume && file.is_none() && !step.accept {
        return Err(stale());
    }
    Ok(())
}

fn check_database_journal((resume, rebuild, staged): (bool, bool, bool), database: bool) -> io::Result<()> {
    if staged && (!resume || !database) || rebuild && resume && !staged {
        return Err(stale());
    }
    Ok(())
}

fn check_rebuild(report: &Report, batch: &[Step], expected: Option<&str>) -> io::Result<()> {
    let Some(expected) = expected else { return Ok(()) };
    let preview = report.rebuild.as_ref().filter(|p| p.blocker.is_none() && p.source_fingerprint == expected).ok_or_else(stale)?;
    let selected = batch.iter().filter(|step| step.item.kind != business_db::KIND).map(|step| step.id.as_str());
    preview.choices(&report.rows, selected).map(drop).map_err(|_| stale())
}

/// 没有待办时可以重复运行。存在待办时不得借初始化器创建默认业务数据。
pub(super) fn apply(store: &mut Store, report: &Report) -> io::Result<()> {
    let applied = apply_pending(store, report);
    if let Err(error) = &applied {
        progress::record_failure(&store.db, error)?;
    }
    applied
}

fn apply_pending(store: &mut Store, report: &Report) -> io::Result<()> {
    // 浏览器档案用同一计划入口，但必须先独立核验布局和活动卷。
    if let Some(expected) = state::<browser::ProfilePlan>(&store.db, browser::PROFILE_PLAN)? {
        Source::check_layout(&store.db, report)?;
        crate::server::filesystem::locations::check_observed_roots()?;
        return browser::apply_profile(store, &expected);
    }
    apply_items(store, report)
}

fn apply_items(store: &mut Store, report: &Report) -> io::Result<()> {
    let mut batch = Step::load(store)?;
    if batch.is_empty() {
        return Ok(());
    }
    // 在续作替换库或写入任一业务源之前拒绝半组或新旧凭据不符。
    let rebuild = rebuild_id(&store.db)?;
    check_receipts(&store.db, batch.iter().map(Step::receipt), rebuild.is_some())?;
    let targets = Targets::locate(store, &batch, report)?;
    let resume = state::<bool>(&store.db, "publishing")?.unwrap_or(false);
    let staged = database_stage(&store.db)?;
    let whole = batch.iter().any(|step| step.before.full_backup().is_some());
    if whole && (rebuild.is_some() || staged.is_some()) {
        return Err(stale());
    }
    let run = DatabaseRun { report, resume, whole, rebuild: rebuild.as_deref(), staged: staged.as_deref() };
    let replacement = publish_database(store, (&batch, &targets), run)?;
    // 整库已在同一候选上验证；只需下方最终回读，无须为每条记录重复扫描所有卷。
    if rebuild.is_none() {
        for step in &mut batch {
            targets.finish_step(store, step, replacement)?;
        }
    }
    finish(store, batch, replacement)
}

// 这些状态取自同一轮待办，不能在续作和首次发布之间重新解释。
struct DatabaseRun<'a> {
    report: &'a Report,
    resume: bool,
    whole: bool,
    rebuild: Option<&'a str>,
    staged: Option<&'a str>,
}

fn publish_database(store: &mut Store, (batch, targets): (&[Step], &Targets), run: DatabaseRun<'_>) -> io::Result<Option<(u64, u64)>> {
    let DatabaseRun { report, resume, whole, rebuild, staged } = run;
    let commit = database_commit(batch, (resume, rebuild.is_some(), staged.is_some()))?;
    if !resume {
        check_rebuild(report, batch, rebuild)?;
    }
    let resumed = staged.map(|id| targets.resume_database(store, batch, (report, id))).transpose()?;
    let (report, replacement) = resumed.as_ref().map_or((report, None), |(fresh, identity)| (fresh, Some(*identity)));
    // 替换续作先回读已经发布的库，预检其余步骤时仍使用这一轮的新现场。
    let needed = targets.preflight(batch, (report, resume), replacement)?;
    if whole {
        return Ok(replacement);
    }
    let published = targets.database(store, batch, (needed, resume, rebuild, commit))?;
    Ok(published.or(replacement))
}
