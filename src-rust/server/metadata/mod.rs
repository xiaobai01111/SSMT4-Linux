//! 恢复库使用独立协议。页面只获得校验结果和宿主生成的选择 ID，不获得业务载荷。
pub(super) mod browser;
pub(super) mod business_db;
mod command;
mod comparison;
pub(super) mod configuration;
mod diagnostic_report;
mod fixed;
mod game_archive;
mod game_files;
pub(super) mod history;
pub(super) mod installs;
pub(super) mod layout;
mod objects;
pub(super) mod personal;
mod plan;
mod portable_settings;
mod rebuild;
mod rebuild_receipt;
mod receipts;
pub(super) mod resources;
mod scan;
mod session;
mod witness;

// 线速上限为 JSON 转义和目标目录留空间；摘要正文另有更小的字节上限。
pub const DIAGNOSTIC_EXPORT_INPUT_LIMIT: usize = 128 * 1024;
pub const PORTABLE_SETTINGS_INPUT_LIMIT: usize = 64 * 1024;

mod directions;
mod groups;
mod package_issue;
pub(crate) use fixed::registered_download_device;
pub(crate) use groups::{Delta, finish_batch, prepare_batch, prepare_deletion};

use crate::server::game_install::import_recovery as directory_imports;
pub(crate) use browser::{browser_profile_root, has_fixed_browser_profile, relocate_browser_profile};
pub use command::ui_metadata;
pub(crate) use fixed::is_managed_fixed;
pub(crate) use receipts::{finish, prepare_change, prepared_deletion, unprotected};
use serde_json::Value;
pub use session::Session;
use std::{
    collections::BTreeMap,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
};

/// 业务键是相对于当前配置/数据根的逻辑身份，不是用于覆盖现场的路径。
#[derive(Clone, Debug)]
pub(crate) struct Item {
    pub kind: String,
    pub key: String,
    pub value: Value,
}
#[derive(Default)]
pub(crate) struct Snapshot {
    // 仅库结构不能直接使用时采集；不兼容旧库仍不得作为普通逐项还原的目标。
    rebuild: Option<rebuild::Origin>,
    /// 经核对的主库对象；同一库的正常提交不改变身份。
    database_file: Option<(u64, u64)>,
    /// 文件系统提供的创建时间区分同一设备上回收重用的 inode。
    database_birth: Option<(i64, u32)>,
    /// 与公开业务项同一事务读取的私有恢复提交凭据。
    database_commit: Option<String>,
    /// 与启动配置同一快照核验的现有游戏登记。
    profile_registrations: std::collections::BTreeSet<String>,
    /// 固定索引确认不存在，不表示活动卷上的任一业务数据也不存在。
    layout_absent: bool,
    /// 捕获到异常或持有独占租约时，检查可信档案是否缺失或已经清空。
    suspect_browser_profile: bool,
    /// 批次未选中的可信头不阻止进入新档案；仍可按项复查和明确还原。
    held_browser_heads: Vec<(String, String, i64)>,
    /// 大原件只持有打开的文件，待用户选择或初次建库时按摘要流式归档。
    pub blobs: BTreeMap<String, File>,
    /// 浏览器来源未挂载、运行态交接未完成；不能将这些缺少的值解析为删除。
    pub deferred: std::collections::BTreeSet<(String, String)>,
    /// 业务写者暂持锁。只有已确认存在其他会话的只读检查才将这一域推迟。
    pub contended: std::collections::BTreeSet<(String, String)>,
    pub items: Vec<Item>,
    /// 通过原版证据和任务冲突检查的活动安装，可用来核对同一可信恢复副本。
    pub game_archive_ready: std::collections::BTreeSet<String>,
    pub issues: Vec<(String, String, String)>,
    /// 同一作用域通过验证的 .bak 只作为额外候选，不改变活动项的结果。
    pub backups: Vec<Item>,
    full_global_backup: Option<configuration::full_backup::Candidate>,
    /// 不可解析但可安全保全的源文件指纹，不把原始字节写入普通恢复包。
    pub witnesses: BTreeMap<(String, String), String>,
}
fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}
fn sql(error: rusqlite::Error) -> io::Error {
    io::Error::new(storage_kind(&error).unwrap_or(io::ErrorKind::Other), error)
}

fn database_io(error: crate::server::database::DatabaseError) -> io::Error {
    io::Error::new(storage_kind(&error).unwrap_or(io::ErrorKind::Other), error)
}

fn storage_kind(mut cause: &(dyn std::error::Error + 'static)) -> Option<io::ErrorKind> {
    loop {
        if let Some(sqlite) = cause.downcast_ref::<rusqlite::Error>()
            && sqlite.sqlite_error_code() == Some(rusqlite::ErrorCode::DiskFull)
        {
            return Some(io::ErrorKind::StorageFull);
        }
        let Some(error) = cause.downcast_ref::<io::Error>() else {
            cause = cause.source()?;
            continue;
        };
        if matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
            return Some(error.kind());
        }
        // io::Error 的内部错误也可能带 SQLite 的磁盘已满诊断。
        cause = error.get_ref()?;
    }
}

// 旧头和对象仍保留；这些种类只允许通过对应的旧档案入口浏览，不再参与恢复。
fn is_retired_kind(kind: &str) -> bool {
    matches!(kind, configuration::LEGACY_GLOBAL | configuration::LEGACY_LOG) || history::is_kind(kind)
}
pub(crate) fn initialized() -> io::Result<bool> {
    fixed::Store::existing().map(|s| s.is_some())
}

// 首启标志与 schema 头缺一不可；恢复库不可读时没有自动建库授权。
pub(super) fn first_database() -> io::Result<bool> {
    let Some(store) = fixed::Store::existing()? else { return Ok(true) };
    if !scan::state::<bool>(&store.db, "initializing")?.unwrap_or(false) {
        return Ok(false);
    }
    store
        .db
        .query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM heads WHERE kind='database' AND key='schema')",
            [],
            crate::server::database::first_column,
        )
        .map_err(sql)
}

/// 首次正常引导才允许默认配置落盘；已有删除凭据与受损配置不能触发播种。
pub(crate) fn first_boot() -> io::Result<bool> {
    let Some(s) = fixed::Store::existing()? else {
        return Ok(true);
    };
    if !scan::state::<bool>(&s.db, "initializing")?.unwrap_or(false) {
        return Ok(false);
    }
    // 有可信关联的缺失文档必须先交用户决定，不能由默认设置替代。
    s.db.query_row("SELECT NOT EXISTS(SELECT 1 FROM heads WHERE kind=?1)", [configuration::HOME], crate::server::database::first_column)
        .map_err(sql)
}

/// 必须在布局租约内使用；每轮独占维护重新读取，不能沿用上一次运行的目录。
fn roots() -> io::Result<(PathBuf, PathBuf)> {
    let d = crate::server::filesystem::UserDirs::current()?;
    Ok((d.data_dir(), d.config_dir()))
}

fn required_store() -> io::Result<fixed::Store> {
    fixed::Store::existing()?.ok_or_else(|| invalid("恢复库未建立"))
}
/// 大对象必须验证后才允许替代本次已登记安装的原件。
pub(crate) fn open_blob(digest: &str) -> io::Result<File> {
    let store = required_store()?;
    objects::registered(&store.db, &store.objects, digest)
}

pub(crate) fn store_blob_expected(reader: impl Read, expected: &str) -> io::Result<()> {
    let mut store = required_store()?;
    store.with_objects(|s| objects::stream_expected(&s.db, &s.objects, (reader, expected)).map(drop))
}

type IndependentRestore = fn((&Path, &Path), &Item, Option<&str>) -> io::Result<()>;

// 同一个分派表定义预检与写入的支持范围；读者不能获得任意目标路径。
struct Independent {
    preflight: fn((&Path, &Path), &Item) -> io::Result<()>,
    restore: IndependentRestore,
}

impl Independent {
    const LAYOUT: Self = Self { preflight: |(d, c), item| layout::preflight_write(d, c, item), restore: layout::restore };
    const GAME_FILES: Self = Self { preflight: game_files::preflight_write, restore: game_files::restore };
    // 浏览器的方向由当前档案核对，不使用其他域的文件见证。
    const BROWSER: Self = Self { preflight: |_, item| browser::preflight(item), restore: |_, item, _| browser::restore(item) };

    fn for_kind(kind: &str) -> io::Result<Self> {
        match kind {
            "layout" => Ok(Self::LAYOUT),
            game_files::KIND => Ok(Self::GAME_FILES),
            kind if browser::is_kind(kind) => Ok(Self::BROWSER),
            _ => Err(invalid("项目不支持独立还原")),
        }
    }
}

fn preflight_write(d: &Path, c: &Path, item: &Item) -> io::Result<()> {
    (Independent::for_kind(&item.kind)?.preflight)((d, c), item)
}

fn restore(roots: (&Path, &Path), item: &Item, witness: Option<&str>) -> io::Result<()> {
    (Independent::for_kind(&item.kind)?.restore)(roots, item, witness)
}
