//! 恢复测试使用正式文件、目录锁、账本迁移和发布入口；仅停进程的位置可选。

mod crashes;
mod failures;
mod missing;
mod worker;

use super::super::{
    Store,
    disk::Disk,
    journal,
    ledger::Ledger,
    manifest::{self, INDEX, PACKAGE},
    tests::{CHILD_FIXTURE, INDEX_FIXTURE, seed_bundle},
};
use super::probe;
use crate::server::{
    database::Database,
    filesystem::{open_child, open_existing},
    resource_version::ResourceVersion::{self, Legacy},
};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

const PROTON: &str = "Proton/sources.toml";
const DXVK: &str = "Dxvk/sources.toml";
const EXTRA: &str = "Extra/sources.toml";
const DB: &str = "state.sqlite3";
const ACTIVE: &str = "active";
const LOG: &str = "cache/resource/publication.json";
const INITIAL_VERSION: ResourceVersion = Legacy(1);
const NEW_VERSION: ResourceVersion = Legacy(4);

fn initialized() -> io::Result<tempfile::TempDir> {
    // 临时根与实际分发模板独立。退出 Store 后才能让子进程锁定该目录。
    let root = tempfile::tempdir()?;
    drop(open_at(root.path())?);
    Ok(root)
}

// 只打开真实缓存和活动目录；后续 Store 的排他锁与子进程看到的是同一把锁。
fn locked(root: &Path) -> io::Result<Disk> {
    let parent = open_existing(root)?;
    let active = open_child(&parent, Path::new(ACTIVE))?;
    let cache = open_child(&parent, Path::new("cache"))?;
    Disk::lock(active, open_child(&cache, Path::new("resource"))?)
}

pub(in crate::server::resource_updater) fn open_at(root: &Path) -> io::Result<Store> {
    // 活动树、缓存和数据库各有独立的位置；移动活动树不会同时移走恢复依据。
    let db = Database::open_at(&root.join(DB)).map_err(io::Error::other)?;
    let bundle = root.join("bundle");
    if !bundle.try_exists()? {
        seed_bundle(&bundle)?;
    }
    Store::from_parts(locked(root)?, db, &bundle)
}

fn candidate(path: &str, version: ResourceVersion) -> io::Result<Vec<u8>> {
    // 同一份合成夹具用于首次引导和后续变更，动态新增项也无需真实分发目录。
    let text = if path == INDEX { INDEX_FIXTURE } else { CHILD_FIXTURE };
    let previous = manifest::header_version(text.as_bytes())?;
    Ok(text.replacen(&format!("version = {previous}"), &format!("version = {}", serde_json::to_string(&version)?), 1).into_bytes())
}

// 故障样本直接写入磁盘，不经过自动修复入口；失败时报告具体样本和原始 I/O 类型。
pub(in crate::server::resource_updater) fn write_sample(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let result = fs::write(path, bytes);
    result.map_err(|e| io::Error::new(e.kind(), format!("写入测试样本 {}：{e}", path.display())))
}

fn ledger(root: &Path) -> io::Result<Ledger> {
    // 这是测试对实际 package.toml 的独立观测，不会等待或触发恢复。
    let bytes = fs::read(root.join(ACTIVE).join(PACKAGE))?;
    Ledger::from_bytes(&bytes)
}

// 只有裸文件不存在才是合法中间状态；读取、解析或权限错误都应让测试失败。
fn read_optional(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let observed = fs::read(path);
    match observed {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io::Error::new(e.kind(), format!("读取测试样本 {}：{e}", path.display()))),
    }
}

// 不经过恢复入口核对样本，避免重新打开 Store 自己改动待检查的状态。
pub(in crate::server::resource_updater) fn assert_sample(path: &Path, expected: &[u8]) -> io::Result<()> {
    assert_eq!(read_optional(path)?.as_deref(), Some(expected), "{}", path.display());
    Ok(())
}

fn active_version(root: &Path, path: &str) -> io::Result<Option<ResourceVersion>> {
    // 测试在子进程被杀后读裸字节，才能精确验证恢复前的中间状态。
    read_optional(&root.join(ACTIVE).join(path))?.map(|bytes| manifest::validate_local(path, &bytes)).transpose()
}

fn log_phase(root: &Path) -> io::Result<Option<journal::Phase>> {
    // 只观察文件，不获取目录锁，也不触发业务恢复。
    #[derive(serde::Deserialize)]
    struct Header {
        phase: journal::Phase,
    }
    read_optional(&root.join(LOG))?.map(|bytes| Ok(serde_json::from_slice::<Header>(&bytes)?.phase)).transpose()
}
