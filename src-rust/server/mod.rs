//! App 在初始化成功后负责关闭 Core，关闭期间的后台任务错误也会传给进程入口。

pub(crate) mod cache_management;
mod config;
mod core;
mod database;
pub(crate) mod development;
pub mod download;
mod filesystem;
pub(crate) use filesystem::runtime;
pub(crate) mod game_install;
mod game_launch;
mod game_media;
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
#[cfg(ssmt4_database_dev)]
pub use database::ui_onboarding;
pub use database::{DATABASE_USAGE, database_command};
pub use game_launch::{PROFILE_EDIT_LIMIT, runtime_query, runtime_worker, ui_game_profile};
pub use game_media::{MEDIA_REQUEST_LIMIT, ui_game_media};
// 桌面助手读写与游戏启动共用的导入器设置，不在此执行游戏。
pub use filesystem::runtime::release::{
    LEGACY_SELECTION_ENV as LEGACY_RUNTIME_SELECTION_ENV, SELECTION_ENV as RUNTIME_SELECTION_ENV, Session as RuntimeSession,
    export as export_runtime, legacy_warning as runtime_legacy_warning,
};
pub use migoto::ui_migoto;
pub use resource_updater::{RESOURCE_UPDATE_USAGE, resource_command, update_resources_from_git, validate_runtime};
// 存储助手与宿主在同一处取得有效布局和生命周期锁。
pub use filesystem::locations::writer_session;
pub use filesystem::locations::{storage_session, ui_storage};
pub(crate) use system::library_probe_exit;
pub use system::{system_electron, ui_autostart, ui_host_info, ui_minidump, ui_system_dependencies, ui_system_info};

use self::config::{Config, Scope};
use self::core::{Core, CoreError, CoreResult, ErrorCode};
use self::database::{Database, DatabaseError};
use logging::{Event, Level, Logger};
use std::{error::Error, io};

/// 仅配对的原生管道和有效操作号使用窗口回执，直接调用仍按原命令行协议输出。
pub(super) fn window_operation_id() -> Option<String> {
    if std::env::var_os("SSMT4_NATIVE_LOG_PIPE").as_deref() != Some("1".as_ref()) {
        return None;
    }
    std::env::var("SSMT4_OPERATION_ID").ok().filter(|id| logging::valid_operation(id))
}

#[derive(Debug, PartialEq, Eq)]
enum StartupResources {
    Ready,
    Missing,
    Busy,
}

/// 只在正式业务引导后交付资源和目录状态。
pub fn storage_bootstrap(out: impl io::Write) -> io::Result<()> {
    let config = Config::for_user()?;
    config.load(Scope::Global)?;
    let mut db = startup_database(&config, true)?;
    filesystem::locations::storage_bootstrap(startup_resources(config, &mut db, true)?, out)
}

/// 桌面独立区分业务库和其他启动源；坏配置或资源不会禁用健康数据库。
pub fn desktop_bootstrap(session: &metadata::Session, out: impl io::Write) -> (bool, io::Result<()>) {
    let config = match Config::for_user() {
        Ok(config) => config,
        Err(error) => return (false, Err(error)),
    };
    let publish_defaults = !session.recovery();
    let loaded = startup_config(&config, publish_defaults);
    let database = startup_database(&config, loaded.is_ok() && publish_defaults);
    let ready = database.is_ok();
    let state = match (loaded, database) {
        (Ok(()), Ok(mut db)) => {
            startup_resources(config, &mut db, false).and_then(|resources| filesystem::locations::storage_bootstrap(resources, out))
        }
        (Err(config), Err(database)) => Err(io::Error::other(format!("{config}；{database}"))),
        (Err(error), _) | (_, Err(error)) => Err(error),
    };
    (ready, state)
}

fn startup_config(config: &Config, publish_defaults: bool) -> io::Result<()> {
    if publish_defaults { config.load(Scope::Global) } else { config.observe(Scope::Global) }.map(drop)
}

fn startup_database(config: &Config, allow_first: bool) -> io::Result<Database> {
    let first = allow_first && metadata::first_database().unwrap_or(false);
    let db = Database::open_startup_at(config.directory_handle(), first).map_err(io::Error::other)?;
    // 打开已有文件不代表已通过完整性检查，更不能把结构损坏交给业务服务。
    let conn = db.read_connection().map_err(io::Error::other)?;
    let tx = conn.unchecked_transaction().map_err(io::Error::other)?;
    database::verify_snapshot(&tx).map_err(|error| io::Error::other(format!("业务数据库 ssmt4.sqlite3 无法通过校验：{error}")))?;
    tx.finish().map_err(io::Error::other)?;
    Ok(db)
}

// 配置租约固定主数据与配置根；旧清单在新库迁移成功后才允许导入和解绑。
fn startup_resources(config: Config, db: &mut Database, wait: bool) -> io::Result<StartupResources> {
    proton::migrate_catalogs(db)?;
    resource_updater::Store::startup(config, db, wait)
}

// 服务启动前的业务错误保留原始因果链，恢复报告另行记录。
fn initialization_error(cause: impl Error + Send + Sync + 'static) -> CoreError {
    CoreError::new(ErrorCode::Initialization, cause)
}

/// 先确定并加载全局配置，数据库成功完成迁移后才允许启动后续服务。
fn initialize(database: &mut Option<Database>, logger: &Logger, recovery: bool) -> CoreResult<bool> {
    let config = Config::for_user().map_err(initialization_error)?;
    startup_config(&config, !recovery).map_err(initialization_error)?;
    let _ = logger.rust(Event::new(Level::Debug, ("config", "global_loaded"), "全局配置已加载"));
    let mut db = startup_database(&config, !recovery).map_err(initialization_error)?;
    let resources = startup_resources(config, &mut db, false).map_err(initialization_error)?;
    *database = Some(db);
    // 不将丢失的资源报告为就绪，健康业务库仍提供未受影响的能力。
    let event = match resources {
        StartupResources::Ready => Event::new(Level::Info, ("core", "storage_ready"), "数据库和本地资源已就绪"),
        StartupResources::Missing => Event::new(Level::Warning, ("core", "resource_missing"), "资源目录未就绪，继续启动"),
        StartupResources::Busy => Event::new(Level::Debug, ("core", "resource_busy"), "资源目录正忙，继续启动，稍后复查"),
    };
    let _ = logger.rust(event);
    // 主机启动失败仍走同一关闭流程；已打开的数据库句柄在此之前已登记。
    startup::run().map_err(initialization_error)?;
    Ok(resources != StartupResources::Busy)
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
    let session = metadata::Session::start().map_err(initialization_error)?;
    if session.recovery() {
        let _ = logger.rust(Event::new(Level::Warning, ("core", "metadata_attention"), session.reason()));
    }
    let core = Core::new();
    let mut database = None;
    let mut resources_checked = false;
    let lifecycle = core
        .start(|| initialize(&mut database, logger, session.recovery()).map(|done| resources_checked = done))
        .and_then(|()| core.stop());
    // 保持连接直到 Core 收回任务。启动输出失败时，已取得的数据库也在此显式关闭。
    let result = finish(lifecycle, database.map_or(Ok(()), Database::shutdown));
    finish_recovery(session, logger, result.is_ok().then_some(resources_checked));
    result
}

// 恢复核验独立于业务生命周期；关闭后不能用恢复库故障覆盖业务结果。
fn finish_recovery(mut session: metadata::Session, logger: &Logger, resources_checked: Option<bool>) {
    if let Some(checked) = resources_checked
        && let Err(error) = session.initialized(checked)
    {
        let _ = logger.rust(
            Event::new(Level::Warning, ("core", "metadata_initialized"), "恢复库初始化回执未记录")
                .with_error("METADATA_INITIALIZED", &error),
        );
        let _reported = session.bootstrap_error(&error);
    }
    if let Err(error) = session.finish_shutdown(resources_checked.is_some()) {
        let _ = logger
            .rust(Event::new(Level::Warning, ("core", "metadata_closed"), "恢复库关闭核验未完成").with_error("METADATA_CLOSED", &error));
    }
}

/// 宿主在回调返回之前持有下载服务。先等待工人结算文件日志，再交还布局租约；
/// 关停失败由调用方接收，不能把未持久化的进度报告为已保存。
pub fn with_download_service<T>(serve: impl FnOnce(&download::DownloadManager) -> T) -> Result<T, download::DownloadError> {
    let service = download::DownloadManager::new()?;
    let value = serve(&service);
    service.shutdown()?;
    Ok(value)
}
