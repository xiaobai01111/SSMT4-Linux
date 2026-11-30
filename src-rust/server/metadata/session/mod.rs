//! 一次真正启动只建一份会话。共享租约持有到业务写者退出，单纯断管不写干净标记。
mod closing;
mod report;
mod startup;

use super::{browser, fixed::Store, invalid, roots, scan};
use crate::server::filesystem::locations;
use std::{
    fs::File,
    io,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

pub(super) use report::{current, disabled, publish};
pub(super) use startup::initialized_session;

// 展示时间来自系统时钟；不可用时传播错误而不是写入伪造的关闭时间。
fn now() -> io::Result<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?.as_secs())
}
// 在激活延迟迁移前保存这轮检查结果和原布局，避免把迁移误当可信基线。
struct Inspection {
    owner: bool,
    recovery: bool,
    reason: String,
    original_roots: Option<(PathBuf, PathBuf)>,
}

impl Inspection {
    // 真正打开原档案只允许在独占阶段；共享会话只能观察现有读数。
    fn run(id: &str, owner: bool) -> Self {
        let result = if owner { browser::maintenance(|| startup::exclusive(id)) } else { startup::shared() };
        let (recovery, reason) = match result {
            Ok(report) => (report.recovery(), report.startup_reason().unwrap_or("启动器数据与可信版本不一致").to_owned()),
            Err(error) => (true, error.to_string()),
        };
        // 恢复可能重新发布布局；迁移比较的是此刻的活动根，而非进程启动时的猜测。
        Self { owner, recovery, reason, original_roots: roots().ok() }
    }

    fn after_migration(&mut self) -> io::Result<()> {
        if self.recovery || !self.owner || roots().ok() == self.original_roots {
            return Ok(());
        }
        // 控制层已完成布局迁移并降为共享租约，重新核对绑定，不在新根重建基线。
        let mut store = Store::existing()?.ok_or_else(|| invalid("恢复库未建立"))?;
        let report = scan::build(&store, scan::capture()?)?;
        self.recovery = report.recovery();
        if let Some(reason) = report.startup_reason() {
            self.reason = reason.to_owned();
        }
        publish(&mut store, &report).map(drop)
    }
}

/// 文件租约与原生会话同寿命。托管和独立入口都通过这一对象收口。
pub struct Session {
    id: String,
    lease: File,
    // 初始化与可信头发布必须连在同一临界区；桌面运行时只保留布局租约。
    startup: Option<File>,
    owner: bool,
    recovery: bool,
    reason: String,
}
impl Session {
    // 控制层只有在检查通过且独占时才可激活挂起的布局变更。
    pub fn start() -> io::Result<Self> {
        let startup = locations::startup_gate()?;
        let id = uuid::Uuid::new_v4().to_string();
        let mut inspection = None;
        let lease = locations::recovery_session(|owner| {
            let result = Inspection::run(&id, owner);
            let allow_migration = !result.recovery;
            inspection = Some(result);
            Ok(allow_migration)
        })?;
        let mut result = inspection.ok_or_else(|| invalid("布局未返回启动检查结果"))?;
        result.after_migration()?;
        let startup = (!result.recovery).then_some(startup);
        Ok(Self { id, lease, startup, owner: result.owner, recovery: result.recovery, reason: result.reason })
    }
    pub fn id(&self) -> &str {
        &self.id
    }
    pub fn recovery(&self) -> bool {
        self.recovery
    }
    pub fn reason(&self) -> &str {
        &self.reason
    }
    // 恢复模式也可能持租约；不能仅据 UI 模式推断布局是否独占。
    pub fn other_sessions(&self) -> bool {
        !self.owner
    }
    /// 原生业务引导仍可能失败。受限页应显示本次失败，而不是上一次成功的检查。
    pub fn bootstrap_error(&mut self, cause: &io::Error) -> io::Result<()> {
        let _startup = self.startup.take();
        self.recovery = true;
        if !self.owner {
            return Ok(());
        }
        let mut store = Store::existing()?.ok_or_else(|| invalid("恢复库未建立"))?;
        let mut s = scan::capture()?;
        s.issues.push(("bootstrap".into(), "startup".into(), format!("业务初始化失败：{}", cause.kind())));
        let report = scan::build(&store, s)?;
        publish(&mut store, &report).map(drop)
    }
    // 成功路径才通知正式默认值已发布，恢复窗口和共享观察者不更新标识。
    pub fn initialized(&mut self) -> io::Result<()> {
        let _startup = self.startup.take();
        if !self.owner || self.recovery {
            return Ok(());
        }
        initialized_session(&self.id)
    }
    pub fn finish_shutdown(self, clean: bool) -> io::Result<()> {
        // 等业务写者退出后释放共享租约，随后在独占阶段核对并收尾本轮。
        drop(self.lease);
        if !self.owner {
            return Ok(());
        }
        let exit = closing::Exit { clean_exit: clean, normal_mode: !self.recovery };
        closing::run(&self.id, exit)
    }
}
