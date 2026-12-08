//! 主库存已提交的安装快照；
//! 类别锁内把缓存意图叠加到快照，供发布和卸载恢复。

mod allocation;
mod cache;
mod journal;
pub(crate) mod recovery;
mod reserve;
mod transition;

use super::{catalog, database, kind::Kind, layout, library::Receipt};
pub(crate) use cache::cache_scan_root;
pub(super) use cache::release_root;
pub(crate) use journal::check_relocation;
pub(super) use journal::read_intent;
pub(super) use reserve::{adopt, reserve};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::io;
pub(super) use transition::{abort, committed, complete, detached, removed, removing, settle};

/// 统一的读取视图。末五个操作字段只在缓存日志中持久化，绝不从安装表读取。
#[derive(Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Row {
    pub id: String,
    pub family_name: String,
    pub version: String,
    pub family_id: Option<String>,
    pub arch: Option<String>,
    pub family_dir: String,
    pub version_dir: String,
    pub install_job: Option<i64>,
    pub package_type: String,
    // 旧收据允许空家族/版本；记录原始缺省而非放宽匹配条件。
    receipt_defaults: u8,
    pub state: String,
    pub remove_token: Option<String>,
    pub detached: bool,
    // 只有本次迁移或卸载有权使用这两个短期身份；终态行总是 None。
    pub object_id: Option<[u8; 16]>,
    pub staging_id: Option<[u8; 16]>,
}

const EMPTY_FAMILY: u8 = 1;
const EMPTY_VERSION: u8 = 2;
const NO_SOURCE: u8 = 4;

fn conflict() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "组件操作日志、安装登记或冻结位置不一致")
}

impl Row {
    // 日志和 SQL 均是外部持久化输入。
    // 冻结分量必须在进入任何 openat 之前检验。
    fn valid(&self) -> bool {
        catalog::valid_id(&self.id)
            && layout::frozen(&self.family_dir)
            && layout::frozen(&self.version_dir)
            && matches!(self.package_type.as_str(), "binary" | "source" | "unknown")
            && !self.family_name.is_empty()
            && !self.version.is_empty()
            && self.receipt_defaults <= 7
            && (self.receipt_defaults & EMPTY_FAMILY == 0 || self.family_name == "其他本地版本")
            && (self.receipt_defaults & EMPTY_VERSION == 0 || self.version == self.id)
    }

    fn overlaps(&self, other: &Self) -> bool {
        self.id == other.id || (self.family_dir == other.family_dir && self.version_dir == other.version_dir)
    }

    // 文件状态不参与比较；
    // 主库中不同任务签发的同名安装不能当作幂等重放。
    fn same_installation(&self, other: &Self) -> bool {
        self.id == other.id
            && self.install_job == other.install_job
            && self.family_dir == other.family_dir
            && self.version_dir == other.version_dir
            && self.family_id == other.family_id
            && self.family_name == other.family_name
            && self.version == other.version
            && self.arch == other.arch
            && self.package_type == other.package_type
            && self.receipt_defaults == other.receipt_defaults
    }

    // 用缺省位还原收据而非反向解析冻结目录；
    // 目录可能经过转义或限长处理。
    fn raw_field<'a>(&self, flag: u8, value: &'a str) -> &'a str {
        if self.receipt_defaults & flag == 0 { value } else { "" }
    }

    // 有发布签名就必须逐字核对所处位置；
    // 仅旧收据允许没有此签名。
    pub fn matches(&self, r: &Receipt) -> bool {
        let source = self.family_id.as_deref().filter(|_| self.receipt_defaults & NO_SOURCE == 0);
        self.id == r.id
            && self.install_job == r.install_job
            && self.arch == r.arch
            && source == r.family_id.as_deref()
            && self.raw_field(EMPTY_FAMILY, &self.family_name) == r.family
            && self.raw_field(EMPTY_VERSION, &self.version) == r.version
            && r.published.as_ref().is_none_or(|p| p.family_dir == self.family_dir && p.version_dir == self.version_dir)
    }
}

// 单处声明列顺序，目录占用查询与主键查询都使用同一个受检解码器。
macro_rules! projection {
    ($before:literal, $after:literal) => {
        concat!(
            $before,
            "release_id,family_name,version,family_id,arch,family_dir,version_dir,install_job,package_type,receipt_defaults",
            $after
        )
    };
}
use projection;

fn installation(raw: &rusqlite::Row<'_>) -> rusqlite::Result<Row> {
    let (id, family_name, version, family_id, arch, family_dir, version_dir, install_job, package_type, receipt_defaults) =
        raw.try_into()?;
    let row = Row {
        id,
        family_name,
        version,
        family_id,
        arch,
        family_dir,
        version_dir,
        install_job,
        package_type,
        receipt_defaults,
        state: "installed".into(),
        remove_token: None,
        detached: false,
        object_id: None,
        staging_id: None,
    };
    if !row.valid() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(row)
}

fn lookup(db: &Connection, kind: Kind, id: &str) -> rusqlite::Result<Option<Row>> {
    let sql = projection!("SELECT ", " FROM managed_installations WHERE kind=?1 AND release_id=?2");
    db.query_row(sql, params![kind.directory(), id], installation).optional()
}

// 同名附件和同位置可能分别属于两条登记，必须验证所有命中项，不可只看第一行。
// 这一检查在写事务中也会重做，避免按旧快照修改新登记。
fn registered(db: &Connection, kind: Kind, row: &Row) -> rusqlite::Result<bool> {
    let sql = projection!(
        "SELECT ",
        " FROM managed_installations WHERE kind=?1 AND
        (release_id=?2 OR (family_dir=?3 AND version_dir=?4))"
    );
    let mut query = db.prepare(sql)?;
    let mut records = query.query(params![kind.directory(), row.id, row.family_dir, row.version_dir])?;
    let Some(raw) = records.next()? else {
        return Ok(false);
    };
    if !row.same_installation(&installation(raw)?) || records.next()?.is_some() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(true)
}

/// 单项读取暴露当前确实约束该安装的意图，而不是把一个待删除的对象再次签发为可卸载。
pub(super) fn get_by_id(kind: Kind, id: &str) -> io::Result<Option<Row>> {
    let mut db = database()?;
    let conn = db.connection().map_err(io::Error::other)?;
    if let Some(row) = journal::current(kind)? {
        registered(conn, kind, &row).map_err(io::Error::other)?;
        if row.id == id {
            return Ok(Some(row));
        }
    }
    lookup(conn, kind, id).map_err(io::Error::other)
}

// 正在发布或移除的行必须与已登记的安装身份相符。
fn overlay(rows: &mut Vec<Row>, pending: Row) -> io::Result<()> {
    if rows.iter().any(|row| row.overlaps(&pending) && !row.same_installation(&pending)) {
        return Err(conflict());
    }
    // 卸载覆盖已有安装行；预留或重建后的孤立待办按同一排序位置插入。
    match rows.binary_search_by(|row| row.id.cmp(&pending.id)) {
        Ok(index) => rows[index] = pending,
        Err(index) => rows.insert(index, pending),
    }
    Ok(())
}

/// 一个类别最多叠加一条日志；保持 ID 排序，使无锁的列表查询与恢复方看到同一种视图。
pub(super) fn rows(kind: Kind) -> io::Result<Vec<Row>> {
    use crate::server::filesystem::locations;
    let config = locations::read_config_root()?.ok_or_else(|| io::Error::other("业务数据库缺失，禁止自动重建"))?;
    let db = crate::server::database::Database::open_read_only_in(&config).map_err(io::Error::other)?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    // 合并挂起操作之前须按发行号排序，供下方的二分查找使用。
    let sql = projection!("SELECT ", " FROM managed_installations WHERE kind=?1 ORDER BY release_id");
    let mut query = conn.prepare(sql).map_err(io::Error::other)?;
    let rows = query.query_map([kind.directory()], installation).map_err(io::Error::other)?;
    let mut rows = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(io::Error::other)?;
    if let Some(pending) = journal::current(kind)? {
        overlay(&mut rows, pending)?;
    }
    Ok(rows)
}
