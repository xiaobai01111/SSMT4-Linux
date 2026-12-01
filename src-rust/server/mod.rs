//! App 在初始化成功后负责关闭 Core，关闭期间的后台任务错误也会传给进程入口。

pub(crate) mod cache_management;
mod config;
mod core;
mod database;
pub(crate) mod development;
pub mod download;
mod filesystem;
pub(crate) mod game_install;
mod game_launch;
mod http;
pub mod logging;
pub mod metadata;
pub(crate) mod migoto;
mod process_output;
pub mod proton;
mod resource_updater;
mod resource_version;
mod source_catalog;
mod startup;
mod system;
mod task_cache;
mod task_id;
mod task_progress;
mod version_check;
pub use version_check::program_version;

pub use config::ui_preferences;
pub use database::{DATABASE_USAGE, database_command};
#[cfg(ssmt4_database_dev)]
pub use database::ui_onboarding;
pub use game_launch::ui_game_profile;
// 桌面助手读写与游戏启动共用的导入器设置，不在此执行游戏。
pub use migoto::ui_migoto;
pub use resource_updater::{RESOURCE_UPDATE_USAGE, resource_command, update_resources_from_git};
// 存储助手与宿主在同一处取得有效布局和生命周期锁。
pub use filesystem::locations::{desktop_profile, storage_session, ui_storage};
pub(crate) use system::library_probe_exit;
pub use system::{ui_system_dependencies, ui_system_info};

use self::config::{Config, DATABASE_FILE, Scope};
use self::core::{Core, CoreError, CoreResult, ErrorCode};
use self::database::{Database, DatabaseError};
use logging::{Event, Level, Logger};
use std::{error::Error, io};

/// Electron 设置 Chromium 档案路径前先恢复资源，独立启动 Electron 也走这条入口。
pub fn storage_bootstrap(out: impl std::io::Write) -> std::io::Result<()> {
    let config = Config::for_user()?;
    config.load(Scope::Global)?;
    let mut access = startup_resources(config)?;
    let missing = access.prepare_startup()?;
    filesystem::locations::storage_bootstrap(missing, out)
}

// 配置租约固定主数据与配置根；旧清单在新库迁移成功后才允许导入和解绑。
fn startup_resources(config: Config) -> io::Result<resource_updater::Access> {
    let mut db = Database::open_at(&config.directory().join(DATABASE_FILE)).map_err(io::Error::other)?;
    proton::migrate_catalogs(&mut db)?;
    resource_updater::Store::with_database(config, db)
}

// 服务启动前的存储错误统一保留原始因果链，由桌面会话决定是否转入受限恢复。
fn initialization_error(cause: impl Error + Send + Sync + 'static) -> CoreError {
    CoreError::new(ErrorCode::Initialization, cause)
}

/// 先确定并加载全局配置，数据库成功完成迁移后才允许启动后续服务。
fn initialize(database: &mut Option<Database>, logger: &Logger) -> CoreResult<()> {
    let config = Config::for_user().map_err(initialization_error)?;
    config.load(Scope::Global).map_err(initialization_error)?;
    let _ = logger.rust(Event::new(Level::Debug, ("config", "global_loaded"), "全局配置已加载"));
    let mut access = startup_resources(config).map_err(initialization_error)?;
    let missing = access.prepare_startup().map_err(initialization_error)?;
    *database = Some(access.into_database());
    // 降级只涉及资源依赖项；不要将丢失的资源在日志中报告为就绪。
    let event = if missing {
        Event::new(Level::Warning, ("core", "resource_missing"), "资源目录未就绪，继续启动")
    } else {
        Event::new(Level::Info, ("core", "storage_ready"), "数据库和本地资源已就绪")
    };
    let _ = logger.rust(event);
    startup::run().map_err(initialization_error)
}

/// 同时发生生命周期和关闭错误时保留首次失败的错误码、原因链，并报告关闭失败。
fn finish(lifecycle: CoreResult<()>, closed: Result<(), DatabaseError>) -> CoreResult<()> {
    match (lifecycle, closed) {
        (result, Ok(())) => result,
        (Ok(()), Err(error)) => Err(CoreError::new(ErrorCode::Lifecycle, error)),
        (Err(error), Err(close)) => {
            Err(CoreError::Context { operation: format!("关闭数据库也失败（{close}）"), source: Box::new(error) })
        }
    }
}

pub(crate) fn run(logger: &Logger) -> CoreResult<()> {
    let mut session = metadata::Session::start().map_err(initialization_error)?;
    if session.recovery() {
        let reason = session.reason().to_owned();
        let _closed = session.finish_shutdown(false);
        return Err(initialization_error(io::Error::other(reason)));
    }
    let core = Core::new();
    let mut database = None;
    let lifecycle = core.start(|| initialize(&mut database, logger)).and_then(|()| core.stop());
    // 保持连接直到 Core 收回任务。启动输出失败时，已取得的数据库也在此显式关闭。
    let result =
        finish(lifecycle, database.map_or(Ok(()), Database::shutdown)).and_then(|()| session.initialized().map_err(initialization_error));
    let closed = session.finish_shutdown(result.is_ok()).map_err(initialization_error);
    result.and(closed)
}

/// 宿主在回调返回之前持有下载服务。先等待工人结算文件日志，再交还布局租约；
/// 关停失败由调用方接收，不能把未持久化的进度报告为已保存。
pub fn with_download_service<T>(serve: impl FnOnce(&download::DownloadManager) -> T) -> Result<T, download::DownloadError> {
    let service = download::DownloadManager::new()?;
    let value = serve(&service);
    service.shutdown()?;
    Ok(value)
}
