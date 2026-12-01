//! 恢复库使用独立协议。页面只获得校验结果和宿主生成的选择 ID，不获得业务载荷。
pub(super) mod browser;
pub(super) mod business_db;
mod command;
mod comparison;
pub(super) mod configuration;
mod fixed;
pub(super) mod history;
pub(super) mod installs;
pub(super) mod layout;
mod objects;
pub(super) mod personal;
mod plan;
mod rebuild;
mod receipts;
pub(super) mod resources;
mod scan;
mod session;

mod directions;
mod groups;
mod package_issue;
pub(crate) use groups::{Delta, finish_batch, prepare_batch, prepare_deletion};

use crate::server::game_install::import_recovery as directory_imports;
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
    /// 大原件只持有打开的文件，待用户选择或初次建库时按摘要流式归档。
    pub blobs: BTreeMap<String, File>,
    /// 浏览器来源未挂载、运行态交接未完成；不能将这些缺少的值解析为删除。
    pub deferred: std::collections::BTreeSet<(String, String)>,
    /// 业务写者暂持锁。只有已确认存在其他会话的只读检查才将这一域推迟。
    pub contended: std::collections::BTreeSet<(String, String)>,
    pub items: Vec<Item>,
    pub issues: Vec<(String, String, String)>,
    /// 同一作用域通过验证的 .bak 只作为额外候选，不改变活动项的结果。
    pub backups: Vec<Item>,
    /// 不可解析但可安全保全的源文件指纹，不把原始字节写入普通恢复包。
    pub witnesses: BTreeMap<(String, String), String>,
}
fn invalid(s: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, s.into())
}
fn sql(e: rusqlite::Error) -> io::Error {
    io::Error::other(e)
}
pub(crate) fn initialized() -> io::Result<bool> {
    fixed::Store::existing().map(|s| s.is_some())
}

/// 首次正常引导才允许默认配置落盘；已有删除凭据与受损配置不能触发播种。
pub(crate) fn first_boot() -> io::Result<bool> {
    let Some(s) = fixed::Store::existing()? else {
        return Ok(true);
    };
    if !scan::state::<bool>(&s.db, "initializing")?.unwrap_or(false) {
        return Ok(false);
    }
    // 曾保存过的全局配置即使被用户移走，也不能被默认文档补作“首次配置”。
    s.db.query_row("SELECT NOT EXISTS(SELECT 1 FROM heads WHERE kind='config-global')", [], crate::server::database::first_column)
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
    objects::verified(&store.objects, digest)
}

pub(crate) fn store_blob_expected(reader: impl Read, expected: &str) -> io::Result<()> {
    let mut store = required_store()?;
    store.with_objects(|s| objects::stream_expected(&s.db, &s.objects, (reader, expected)).map(drop))
}

// 除布局需检查覆盖见证外，各文件域的预检与写入使用同一种入口。数据库不走文件发布。
type FileAdapter = fn(&Path, &Path, &Item) -> io::Result<()>;
fn adapters(kind: &str) -> io::Result<(FileAdapter, FileAdapter)> {
    match kind {
        k if configuration::is_kind(k) => Ok((configuration::preflight, configuration::restore)),
        k if resources::is_kind(k) => Ok((resources::preflight, resources::restore)),
        k if browser::is_kind(k) => Ok((browser::preflight, browser::restore)),
        _ => Err(invalid("项目不支持独立还原")),
    }
}
fn preflight(d: &Path, c: &Path, item: &Item) -> io::Result<()> {
    if item.kind == "layout" {
        return layout::preflight(d, c, item);
    }
    let (check, _) = adapters(&item.kind)?;
    check(d, c, item)
}
fn restore(roots: (&Path, &Path), item: &Item, witness: Option<&str>) -> io::Result<()> {
    if item.kind == "layout" {
        return layout::restore(roots, item, witness);
    }
    let (_, publish) = adapters(&item.kind)?;
    publish(roots.0, roots.1, item)
}
