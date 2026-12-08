//! 正常关闭回执属于本轮所有者；原 Chromium 页面关闭握手和独占租约缺一不可。
use super::super::{
    browser,
    fixed::Store,
    groups, invalid, objects,
    scan::{self, Report, save, state},
    sql,
};
use super::{now, publish};
use crate::server::filesystem::locations;
use std::io;

pub(super) struct Exit<'a> {
    /// 浏览器明确完成关闭，且宿主业务正常结束。
    pub(super) clean_exit: bool,
    /// 原活动窗口未进入受限恢复模式。
    pub(super) normal_mode: bool,
    pub(super) profile: Option<&'a browser::Profile>,
}

impl Exit<'_> {
    fn verify_profile(&self) -> io::Result<()> {
        self.profile.map_or(Ok(()), browser::Profile::verify_handoff)
    }
}

fn fully_checked(report: &Report) -> bool {
    !report.recovery() && report.snapshot.deferred.is_empty()
}

fn finalize(id: &str, exit: Exit<'_>) -> io::Result<()> {
    let Some(mut store) = Store::existing()? else {
        return Ok(());
    };
    // 共享租约已释放，独占可能在另一个启动之后获得；先校验所有权再更新状态。
    if state::<String>(&store.db, "sessionId")?.as_deref() != Some(id) {
        return Err(invalid("另一会话已接管布局"));
    }
    objects::check_index(&store.db)?;
    let mut snapshot = scan::capture()?;
    exit.verify_profile()?;
    groups::reconcile(&mut store, &mut snapshot)?;
    let report = scan::build(&store, snapshot)?;
    // 受限页面属于临时档案，不能代原活动档案写入「干净一致」。
    let initializing = state::<bool>(&store.db, "initializing")?.unwrap_or(false);
    let clean = exit.clean_exit && exit.normal_mode && !initializing && fully_checked(&report);
    let tx = store.db.transaction().map_err(sql)?;
    save(&tx, "closedAt", now()?)?;
    save(&tx, "clean", clean)?;
    save(&tx, "dirty", !exit.clean_exit)?;
    exit.verify_profile()?;
    let closed = tx.commit();
    closed.map_err(sql)?;
    publish(&mut store, &report).map(drop)
}

pub(super) fn run(id: &str, exit: Exit<'_>) -> io::Result<()> {
    exit.verify_profile()?;
    let checked = locations::exclusive(|| browser::closing(id, || finalize(id, exit)));
    match checked {
        // 另一活动写者尚未退出时保留 dirty，不冒充已完成本轮检查。
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(()),
        other => other,
    }
}
