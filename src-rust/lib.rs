//! 原生宿主和独立启动器共享同一个后端；下载接口不依赖桌面通信协议。

mod checksum;
mod child_process;
mod distribution;
mod project_version;
mod server;
pub use child_process::stop_with_parent;
pub use server::development::{RESOURCE_ENV, development_resources, select_desktop_resources};
pub use server::metadata;
pub use server::{
    LEGACY_RUNTIME_SELECTION_ENV, RUNTIME_SELECTION_ENV, RuntimeSession, export_runtime, runtime_legacy_warning, validate_runtime,
};

use logging::{Event, Level, Logger, Policy};
#[cfg(ssmt4_database_dev)]
pub use server::ui_onboarding;
#[doc(hidden)]
pub use server::{DATABASE_USAGE, MEDIA_REQUEST_LIMIT, PROFILE_EDIT_LIMIT, RESOURCE_UPDATE_USAGE, system_electron, ui_game_media};
pub use server::{
    database_command, desktop_bootstrap, download, logging, program_version, proton, resource_command, runtime_query, runtime_worker,
    storage_bootstrap, storage_session, ui_autostart, ui_game_profile, ui_host_info, ui_migoto, ui_minidump, ui_preferences, ui_storage,
    ui_system_dependencies, ui_system_info, update_resources_from_git, with_download_service, writer_session,
};
use std::{process::ExitCode, time::Instant};

/// 完整构建标识仅用于展示和定位构建，不能作为升级顺序或恢复授权依据。
pub const BUILD_ID: &str = concat!(env!("SSMT4_VERSION"), "-", env!("SSMT4_BUILD_HASH"));

/// 只由本轮桌面宿主向业务助手传递写入禁令；独立救援使用自己的校验和授权。
#[doc(hidden)]
pub const DESKTOP_DATABASE_UNAVAILABLE: &str = "SSMT4_DESKTOP_DATABASE_UNAVAILABLE";

/// 界面按稳定的错误码和参数选择本地化文案，后端保留原始诊断。
#[doc(hidden)]
#[derive(Clone, Debug, serde::Serialize, thiserror::Error)]
#[error("{message}")]
pub struct UiIssue {
    #[serde(rename = "errorCode")]
    pub code: &'static str,
    #[serde(rename = "errorParams", skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub params: std::collections::BTreeMap<String, String>,
    // 原始诊断可能包含本机路径，不纳入结构化的界面响应。
    #[serde(skip)]
    message: std::borrow::Cow<'static, str>,
}

impl UiIssue {
    pub(crate) fn new(code: &'static str, message: impl Into<std::borrow::Cow<'static, str>>) -> Self {
        Self { code, params: Default::default(), message: message.into() }
    }

    pub(crate) fn param(mut self, name: &str, value: String) -> Self {
        self.params.insert(name.into(), value);
        self
    }

    /// 只恢复已经分类的业务错误，不把普通 I/O 失败映射为业务代码。
    pub fn from_io(error: &std::io::Error) -> Option<&Self> {
        error.get_ref()?.downcast_ref()
    }

    pub(crate) fn volume_reason(&self) -> Option<&'static str> {
        match self.code {
            "STORAGE_VOLUME_CHANGED" => Some("dataRecovery.reason.volumeChanged"),
            "STORAGE_VOLUME_UNAVAILABLE" => Some("dataRecovery.reason.volumeUnavailable"),
            "STORAGE_VOLUME_UNVERIFIED" => Some("dataRecovery.reason.volumeUnverified"),
            _ => None,
        }
    }
}

/// 系统探测需要未经其他服务初始化的子进程；只有探测命令会返回状态。
pub fn library_probe_exit() -> Option<ExitCode> {
    server::library_probe_exit()
}

/// 只有持有安装任务执行锁的私有监督助手才能消费一次已持久化的确认。
#[doc(hidden)]
pub fn game_installer_exit() -> Option<ExitCode> {
    server::game_install::installer::supervisor_exit()
}

/// 保留已有原生库调用入口。桌面二进制在解析参数后显式传入本次会话。
pub fn launcher_exit() -> ExitCode {
    library_probe_exit().unwrap_or_else(|| native_exit(&Logger::for_user(Policy::default())))
}

pub fn native_exit(logger: &Logger) -> ExitCode {
    // 计时覆盖完整的启动和关闭，退出码与日志使用同一次运行结果。
    let start = Instant::now();
    let result = server::run(logger);
    let (code, event) = match result {
        Ok(()) => (ExitCode::SUCCESS, Event::new(Level::Info, ("core", "stopped"), "Core 已完成启动和关闭")),
        Err(error) => {
            // 保留已有 CoreError 的稳定类型，并将底层配置或数据库错误作为原因链。
            let kind = format!("{:?}", error.code());
            let event = Event::new(Level::Error, ("core", "lifecycle_failed"), "Core 启动或关闭失败");
            (ExitCode::FAILURE, event.with_error(&kind, &error))
        }
    };
    let _delivered = logger.rust(event.elapsed_since(start));
    code
}
