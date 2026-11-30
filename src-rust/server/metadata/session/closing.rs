//! 正常关闭回执属于本轮所有者；原 Chromium 页面关闭握手和独占租约缺一不可。
use super::super::{
    browser,
    fixed::Store,
    groups, history, invalid, objects,
    scan::{self, Report, save, state},
};
use super::{now, publish};
use crate::server::filesystem::locations;
use std::io;

pub(super) struct Exit {
    /// 浏览器明确完成关闭，且宿主业务正常结束。
    pub(super) clean_exit: bool,
    /// 原活动窗口未进入受限恢复模式。
    pub(super) normal_mode: bool,
}

fn fully_checked(report: &Report) -> bool {
    // 历史读错可能不阻断正常启动，但关闭回执仍不能宣称所有数据已校验。
    !report.recovery()
        && report.snapshot.deferred.is_empty()
        && !report.rows.iter().any(|row| history::is_kind(&row.kind) && row.state == "unavailable")
}

fn finalize(id: &str, exit: Exit) -> io::Result<()> {
    let Some(mut store) = Store::existing()? else {
        return Ok(());
    };
    // 共享租约已释放，独占可能在另一个启动之后获得；先校验所有权再更新状态。
    if state::<String>(&store.db, "sessionId")?.as_deref() != Some(id) {
        return Err(invalid("另一会话已接管布局"));
    }
    objects::check(&store)?;
    let snapshot = scan::capture()?;
    groups::reconcile(&mut store, &snapshot)?;
    let report = scan::build(&store, snapshot)?;
    // 受限页面属于临时档案，不能代原活动档案写入「干净一致」。
    let initializing = state::<bool>(&store.db, "initializing")?.unwrap_or(false);
    let clean = exit.clean_exit && exit.normal_mode && !initializing && fully_checked(&report);
    save(&store.db, "closedAt", now()?)?;
    save(&store.db, "clean", clean)?;
    save(&store.db, "dirty", !exit.clean_exit)?;
    publish(&mut store, &report).map(drop)
}

pub(super) fn run(id: &str, exit: Exit) -> io::Result<()> {
    let checked = locations::exclusive(|| browser::closing(id, || finalize(id, exit)));
    match checked {
        // 另一活动写者尚未退出时保留 dirty，不冒充已完成本轮检查。
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        other => other,
    }
}
