//! 共享租约只能观察；独占阶段才允许播种、核销回执并应用已确认的计划。
use super::super::{
    Snapshot, browser,
    fixed::Store,
    groups, invalid, objects, plan, resources,
    scan::{self, Report, save, state},
    sql,
};
use super::{now, publish};
use std::io;

const OTHER_SESSION: &str = "其他会话仍在使用存储目录";

fn existing() -> io::Result<Store> {
    Store::existing()?.ok_or_else(|| invalid("恢复库未建立"))
}

pub(super) fn shared() -> io::Result<Report> {
    let snapshot = scan::capture()?;
    let store = Store::existing()?.ok_or_else(|| invalid("其他会话仍在使用，未初始化恢复库"))?;
    objects::check_index(&store.db)?;
    let mut report = shared_report(&store, snapshot)?;
    if state::<bool>(&store.db, "initializing")?.unwrap_or(false) {
        // 另一窗口可看到正式初始化的新增项，但没有推进这些可信头的权限。
        for row in report.rows.iter_mut().filter(|r| awaiting_baseline(r)) {
            row.state = "runtime-pending".into();
            row.actions.clear();
        }
    }
    Ok(report)
}

fn shared_report(store: &Store, mut snapshot: Snapshot) -> io::Result<Report> {
    // 只推迟暂持锁的域；其余域仍须报告真实的缺失、损坏或不可读。
    snapshot.deferred.append(&mut snapshot.contended);
    snapshot.issues.push(("session".into(), "lease".into(), OTHER_SESSION.into()));
    // 另一实例不能把重新出现的同名档案作为正常页面打开；只有独占回读能核销这份待办。
    if state::<browser::ProfilePlan>(&store.db, browser::PROFILE_PLAN)?.is_some() {
        snapshot.issues.push(("recovery-plan".into(), "pending".into(), "浏览器档案重建仍待独占核验".into()));
    }
    scan::build(store, snapshot)
}

fn awaiting_baseline(row: &scan::Row) -> bool {
    row.state == "added" && row.generation == 0 && scan::initial_kind(&row.kind)
}

// 只在独占入口运行；已建立但损坏的库会报错，不能退回首次播种。
fn open_or_seed() -> io::Result<(Store, Option<Snapshot>)> {
    if let Some(store) = Store::existing_for_startup()? {
        return Ok((store, None));
    }
    let mut snapshot = scan::capture()?;
    // 没有原卷证据的现场不能播种；恢复库也不能先认领这些根。
    if let Some((_, _, reason)) = snapshot.issues.iter().find(|(kind, _, _)| kind == "layout") {
        return Err(io::Error::other(reason.clone()));
    }
    if let Some((_, _, reason)) = snapshot.issues.iter().find(|(kind, key, _)| kind == "config" && key == "*") {
        return Err(io::Error::other(format!("配置目录不可核验：{reason}")));
    }
    crate::server::filesystem::locations::check_observed_roots()?;
    Store::initial(|store| {
        scan::seed(store, &mut snapshot)?;
        save(&store.db, "initializing", true)
    })?;
    Ok((existing()?, Some(snapshot)))
}

fn mark_started(store: &mut Store, id: &str) -> io::Result<()> {
    // 先记未完成关闭再交回业务初始化；非正常退出留下的标识由本轮报告展示。
    let tx = store.db.transaction().map_err(sql)?;
    let dirty = state::<bool>(&tx, "dirty")?.unwrap_or(false);
    save(&tx, "interrupted", dirty)?;
    save(&tx, "dirty", true)?;
    save(&tx, "clean", false)?;
    save(&tx, "startedAt", now()?)?;
    save(&tx, "sessionId", id)?;
    let committed = tx.commit();
    committed.map_err(sql)
}

fn apply_pending(store: &mut Store, report: Report) -> io::Result<Report> {
    if !plan::pending(&store.db)? {
        return Ok(report);
    }
    // 跨目录恢复可能部分完成；无论成功或失败都重新读取，不能沿用应用前的报告。
    let applied = plan::apply(store, &report);
    let mut snapshot = scan::capture()?;
    if let Err(error) = applied
        && !crate::UiIssue::from_io(&error).is_some_and(|issue| issue.code == resources::BUSY_REASON)
    {
        snapshot.issues.push(("recovery-plan".into(), "pending".into(), error.to_string()));
    }
    scan::build(store, snapshot)
}

fn compare(store: &mut Store, mut snapshot: Snapshot) -> io::Result<Report> {
    scan::adopt_home_games(store, &snapshot)?;
    // 对账只消费本轮实际读到的数据；浏览器尚未握手的键不能结算为删除。
    groups::reconcile(store, &mut snapshot)?;
    scan::adopt_imports(store, &mut snapshot)?;
    scan::build(store, snapshot)
}

fn browser_needs_check(report: &Report) -> bool {
    report.browser_profile_rebuild.is_some()
        || report.rows.iter().any(|row| (row.kind == "browser" || browser::is_kind(&row.kind)) && report.blocks(row))
}

pub(super) fn exclusive(id: &str) -> io::Result<Report> {
    let (mut store, first) = open_or_seed()?;
    objects::check_index(&store.db)?;
    // 在采集前换代，上一窗口的快照不能冒充本次页面握手。首次播种的现场不必重读。
    mark_started(&mut store, id)?;
    let snapshot = match first {
        Some(snapshot) => snapshot,
        None => scan::capture()?,
    };
    let report = compare(&mut store, snapshot)?;
    if !browser::offline_active() && (browser_needs_check(&report) || plan::pending(&store.db)?) {
        // 只在浏览器来源需要核对或待办需要应用时才独占打开原档案。
        // 先释放第一次扫描固定的原件，避免两份恢复快照同时占用文件句柄。
        drop(report);
        return browser::maintenance(|| {
            let verified = compare(&mut store, scan::capture()?)?;
            finish(&mut store, id, verified)
        });
    }
    finish(&mut store, id, report)
}

fn finish(store: &mut Store, id: &str, report: Report) -> io::Result<Report> {
    let report = apply_pending(store, report)?;
    browser::remember_offline(store, id, !browser_needs_check(&report))?;
    publish(store, &report)?;
    Ok(report)
}

/// 仅响应本轮正式初始化成功的通知。其他会话或日后重建的空数据库不能走此路径。
pub(in crate::server::metadata) fn initialized_session(id: &str, resources_ready: bool) -> io::Result<()> {
    let mut store = existing()?;
    if state::<String>(&store.db, "sessionId")?.as_deref() != Some(id) {
        return Err(invalid("会话已改变"));
    }
    if !state::<bool>(&store.db, "initializing")?.unwrap_or(false) {
        return Ok(());
    }
    let mut snapshot = scan::capture()?;
    scan::seed_defaults(&mut store, &mut snapshot, resources_ready)?;
    // 首次独占检查时默认目录可能还没创建；业务引导后的可信布局才允许结束迁入。
    scan::adopt_home_games(&mut store, &snapshot)?;
    let report = scan::build(&store, snapshot)?;
    if resources_ready && report.recovery() {
        return Err(invalid("首次初始化后存在未经认可的数据"));
    }
    // 未验证的资源不结束首次播种；普通复查只对比，不能代替正式引导。
    if resources_ready && !report.resource_pending() {
        save(&store.db, "initializing", false)?;
    }
    publish(&mut store, &report).map(drop)
}
