//! 浏览器数据只能从真实的 Chromium 存储上下文读取，不能通过 LevelDB 文件推断。
//! 在线使用本轮页面提供的严格观测，独占维护才允许打开原档案。
//! Chromium 的来源与目录身份是两个独立的见证，恢复前必须分别核对。
//! 不可读项不会形成空的基线，也不能作为已确认删除。

mod capture;
mod command;
mod identity;
mod migration;
mod native;
mod observation;
mod offline;
mod payload;
mod projection;
mod rebuild;
mod restore;
mod source;
mod worker;

#[cfg(test)]
mod tests;

pub(super) use capture::capture;
pub(crate) use command::auto_enable_on_import;
pub(super) use command::command;
pub(super) use identity::{Profile, is_kind, startup_profile, supports_deletion};
pub(crate) use migration::{has_fixed_browser_profile, root as browser_profile_root};
pub(super) use offline::{active as offline_active, archive_check, attempted, closing, maintenance, remember_offline};
pub(in crate::server) use payload::validate_runtime_preferences;
pub(crate) use rebuild::relocate_browser_profile;
pub(super) use rebuild::{HELD_REASON, PROFILE_PLAN, ProfilePlan, ProfilePreview, apply_profile, preview_profile};
pub(super) use rebuild::{compensation_issue, compensation_root};
pub(super) use restore::{preflight, restore};
pub(super) use source::{command as source_command, review_source};

const UNAVAILABLE: &str = "无法在已登记的 Chromium 档案与来源中核对数据";
pub(super) const OFFLINE_REQUIRED: &str = "dataRecovery.reason.browserOfflineRequired";
const UNOBSERVED: &str = "dataRecovery.reason.browserSourceUnobserved";
const SOURCE_RECHECK: &str = "dataRecovery.reason.browserSourceRecheck";
// 活动页已发现差异时，请求下一轮进入独占复核；这不是恢复授权或新的可信值。
const RECOVERY_ORIGIN: &str = "browserRecoveryOrigin";

fn unavailable() -> std::io::Error {
    super::invalid(UNAVAILABLE)
}
