//! 游戏资源独立升版。
//! 旧整数保持原有 JSON 和 SQLite 类型，点分版本使用文本。

use rusqlite::{
    ToSql,
    types::{FromSql, FromSqlError, FromSqlResult, ToSqlOutput, ValueRef},
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(untagged)]
pub(in crate::server::resource_updater) enum GameVersion {
    Legacy(i64),
    Release(String),
}

impl GameVersion {
    // 只接受三个规范十进制分量，不把游戏本体的预发布标签当成资源版本。
    pub(super) fn valid(&self) -> bool {
        match self {
            Self::Legacy(n) => *n >= 0,
            Self::Release(s) => s.parse::<semver::Version>().is_ok_and(|v| v.pre.is_empty() && v.build.is_empty()),
        }
    }
}

impl FromSql for GameVersion {
    // 登记和安装读取同一类型，损坏的数据库记录不能通过来源一致性校验。
    fn column_result(value: ValueRef<'_>) -> FromSqlResult<Self> {
        let version = match value {
            ValueRef::Integer(n) => Self::Legacy(n),
            _ => Self::Release(value.as_str()?.to_owned()),
        };
        version.valid().then_some(version).ok_or(FromSqlError::InvalidType)
    }
}

impl ToSql for GameVersion {
    // STRICT ANY 保留旧整数的精度，也不会把字符串强制转换成浮点数。
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        match self {
            Self::Legacy(n) => n.to_sql(),
            Self::Release(s) => s.to_sql(),
        }
    }
}
