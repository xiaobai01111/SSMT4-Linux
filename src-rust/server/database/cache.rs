//! 运维缓存按来源占一行，校验标识与数据原子替换，跨进程也能使用同一份结果。

use super::Database;
use rusqlite::{Connection, OptionalExtension};
use serde::{Serialize, de::DeserializeOwned};
use std::io;

// 同一次读或写只借用连接，不在向上游校验时持有 SQLite 事务。
pub(crate) struct CacheEntry<'a> {
    db: &'a Connection,
    key: &'a str,
}

impl Database {
    pub(crate) fn entry<'a>(&'a self, key: &'a str) -> io::Result<CacheEntry<'a>> {
        let db = self.read_connection().map_err(io::Error::other)?;
        Ok(CacheEntry { db, key })
    }
}

impl CacheEntry<'_> {
    pub(crate) fn load<T: DeserializeOwned>(&self) -> io::Result<Option<T>> {
        // 只读可重建的元数据。旧结构或不完整的记录按未命中处理。
        let decode = |row: &rusqlite::Row| {
            let json: String = row.get(0)?;
            Ok(serde_json::from_str(&json).ok())
        };
        let sql = "SELECT value FROM cache WHERE key=?1 AND expires_at>unixepoch()";
        let saved = self.db.query_row(sql, [self.key], decode).optional().map_err(io::Error::other)?;
        Ok(saved.flatten())
    }

    pub(crate) fn save(&self, data: &impl Serialize) -> io::Result<()> {
        let json = serde_json::to_string(data)?;
        // 复用前仍须成功确认 ETag 或提交号，期限只限制长期未访问的旧快照。
        let saved = self.db.execute(
            "INSERT INTO cache(key,value,expires_at) VALUES (?1,?2,unixepoch()+2592000)
             ON CONFLICT(key) DO UPDATE SET value=excluded.value, expires_at=excluded.expires_at",
            (self.key, json),
        );
        saved.map(|_| ()).map_err(io::Error::other)
    }
}
