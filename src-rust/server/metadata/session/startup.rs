//! 共享租约只能观察；独占阶段才允许播种、核销回执并应用已确认的计划。
use super::super::{
    browser,
    fixed::Store,
    groups, invalid, objects, plan,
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
    let mut snapshot = scan::capture()?;
    // 只推迟暂持锁的域；其余域仍须报告真实的缺失、损坏或不可读。
    snapshot.deferred.append(&mut snapshot.contended);
    snapshot.issues.push(("session".into(), "lease".into(), OTHER_SESSION.into()));
    let store = Store::existing()?.ok_or_else(|| invalid("其他会话仍在使用，未初始化恢复库"))?;
    objects::check(&store)?;
    let mut report = scan::build(&store, snapshot)?;
    if state::<bool>(&store.db, "initializing")?.unwrap_or(false) {
        // 另一窗口可看到正式初始化的新增项，但没有推进这些可信头的权限。
        for row in report.rows.iter_mut().filter(|r| awaiting_baseline(r)) {
            row.state = "runtime-pending".into();
            row.actions.clear();
        }
    }
    Ok(report)
}

fn awaiting_baseline(row: &scan::Row) -> bool {
    row.state == "added" && row.generation == 0 && scan::initial_kind(&row.kind)
}

// 只在独占入口运行；已建立但损坏的库会报错，不能退回首次播种。
fn open_or_seed(snapshot: &mut super::super::Snapshot) -> io::Result<Store> {
    if let Some(store) = Store::existing()? {
        return Ok(store);
    }
    // 首次读取整个配置域失败时不发布部分基线；权限恢复后仍应进行同一次初始化。
    if let Some((_, _, reason)) = snapshot.issues.iter().find(|(kind, key, _)| kind == "config" && key == "*") {
        return Err(io::Error::other(format!("配置目录不可核验：{reason}")));
    }
    Store::initial(|store| {
        scan::seed(store, snapshot, true)?;
        save(&store.db, "initializing", true)
    })?;
    existing()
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
    if let Err(error) = applied {
        snapshot.issues.push(("recovery-plan".into(), "pending".into(), error.to_string()));
    }
    scan::build(store, snapshot)
}

pub(super) fn exclusive(id: &str) -> io::Result<Report> {
    let mut snapshot = scan::capture()?;
    let mut store = open_or_seed(&mut snapshot)?;
    objects::check(&store)?;
    // 恢复跨卷写入中断的回执后才比较；合法的源提交无需再由用户认可。
    groups::reconcile(&mut store, &snapshot)?;
    scan::adopt_imports(&mut store, &mut snapshot)?;
    mark_started(&mut store, id)?;
    let report = scan::build(&store, snapshot)?;
    let report = apply_pending(&mut store, report)?;
    // 将离线读数绑定到本轮 ID，供真正的活动窗口握手时核对。
    browser::remember_offline(&mut store, id)?;
    publish(&mut store, &report)?;
    Ok(report)
}

/// 仅响应本轮正式初始化成功的通知。其他会话或日后重建的空数据库不能走此路径。
pub(in crate::server::metadata) fn initialized_session(id: &str) -> io::Result<()> {
    let mut store = existing()?;
    if state::<String>(&store.db, "sessionId")?.as_deref() != Some(id) {
        return Err(invalid("会话已改变"));
    }
    if !state::<bool>(&store.db, "initializing")?.unwrap_or(false) {
        return Ok(());
    }
    let mut snapshot = scan::capture()?;
    scan::seed(&mut store, &mut snapshot, false)?;
    let report = scan::build(&store, snapshot)?;
    if report.recovery() {
        return Err(invalid("首次初始化后存在未经认可的数据"));
    }
    save(&store.db, "initializing", false)?;
    publish(&mut store, &report).map(drop)
}
