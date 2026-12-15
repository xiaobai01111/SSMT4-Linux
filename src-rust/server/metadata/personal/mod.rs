//! 个人数据按稳定键投影；登记路径不授予操作外部目录的权限。

mod capture;
mod credentials;
mod projection;
mod restore;
mod rows;

pub(super) use capture::{capture_db, capture_legacy, capture_readable, keep_readable};
pub(super) use restore::{restore_db, validate_previous_profile};

use super::{Item, Snapshot};
use crate::server::config::DATABASE_FILE;
use projection::project_profile;
use rows::{GLOBAL_KEY, Kind};
use rusqlite::Connection;
use serde_json::Value;
use std::{io, path::Path};

pub(in crate::server) const PROFILE: &str = "game_launch_profiles";

// 与游戏目录一同提交时也只暴露脱敏后的恢复载荷，不把整份个人配置交给登记模块。
pub(in crate::server) fn profile_value(db: &Connection, id: &str) -> io::Result<Option<Value>> {
    Kind::Profile.row(id)?.projected(db)
}

pub(super) fn is_kind(kind: &str) -> bool {
    Kind::named(kind).is_some()
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "个人数据格式或标识无效")
}

/// 一个业务写者只声明它锁定的一条个人记录；仅游戏配置可能有迁移前值。
pub(in crate::server) enum RowChange<'a> {
    Proton(&'a str),
    Profile { id: &'a str, legacy_before: Option<&'a str> },
    MigotoGlobal,
    MigotoImporter(&'a str),
}

impl<'a> RowChange<'a> {
    fn target(self) -> (Kind, &'a str, Option<&'a str>) {
        match self {
            Self::Proton(path) => (Kind::Proton, path, None),
            Self::Profile { id, legacy_before } => (Kind::Profile, id, legacy_before),
            Self::MigotoGlobal => (Kind::Global, GLOBAL_KEY, None),
            Self::MigotoImporter(id) => (Kind::Importer, id, None),
        }
    }
}

/// 持有业务事务时准备恢复凭据，只有源事务提交成功后才能确认。
pub(in crate::server) struct Receipt(Option<String>, Option<Value>);

impl Receipt {
    pub(in crate::server) fn finish(self) -> io::Result<()> {
        super::finish(self.0, self.1.as_ref())
    }
}

pub(in crate::server) fn change<T>(
    db: &Connection,
    target: RowChange<'_>,
    write: impl FnOnce() -> io::Result<T>,
) -> io::Result<(T, Receipt)> {
    // 临时库或测试库不写入真实用户的恢复点。
    if !tracked_database(db) {
        return Ok((write()?, Receipt(None, None)));
    }
    let (kind, key, legacy_before) = target.target();
    let row = kind.row(key)?;
    let before = previous_projection(row, db, legacy_before)?;
    // 锁序固定为业务事务在前，Metadata 事务在后；写者负责处理源事务回滚。
    let value = write()?;
    // 回读同一条记录以包括数据库写者施加的规范化，而非直接采用请求值。
    let after = row.projected(db)?;
    let pending = super::prepare_change((kind.name(), key), before.as_ref(), after.as_ref())?;
    Ok((value, Receipt(pending, after)))
}

fn tracked_database(db: &Connection) -> bool {
    db.path().and_then(|path| Path::new(path).file_name()).is_some_and(|name| name == DATABASE_FILE)
}

fn previous_projection(row: rows::Row<'_>, db: &Connection, legacy_before: Option<&str>) -> io::Result<Option<Value>> {
    match row.projected(db)? {
        Some(value) => Ok(Some(value)),
        // 迁移前的文件值只能在活动库中尚无该记录时参与比较。
        None => Ok(legacy_before.map(|text| project_profile(row.key(), text)).transpose()?.map(|(value, _)| value)),
    }
}
