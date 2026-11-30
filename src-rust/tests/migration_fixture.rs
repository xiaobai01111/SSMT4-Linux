//! 构造必须拒绝的旧系列或未知校验和，不执行历史 SQL。

use rusqlite::{Connection, params};
use std::{error::Error, path::Path};

// 加入真实形状的用户记录，避免只用空历史表测试拒绝。
pub(super) fn seed_legacy(path: &Path, names: &[&str]) -> Result<(), Box<dyn Error>> {
    let db = Connection::open(path)?;
    db.execute_batch(
        "BEGIN;
        CREATE TABLE refinery_schema_history(version INTEGER PRIMARY KEY,name TEXT,applied_on TEXT,checksum TEXT);
        CREATE TABLE proton_imports(path TEXT PRIMARY KEY);
        INSERT INTO proton_imports VALUES('/keep/旧工具');",
    )?;
    // 校验和故意不可信；连续的记录验证失败必须归于身份而不是缺号。
    let mut insert = db.prepare("INSERT INTO refinery_schema_history VALUES (?1,?2,'2024-01-01T00:00:00Z','42')")?;
    for (version, &name) in (1_i32..).zip(names) {
        let inserted = insert.execute(params![version, name])?;
        assert_eq!(inserted, 1);
    }
    db.pragma_update(None, "user_version", i32::try_from(names.len())?)?;
    db.execute_batch("COMMIT")?;
    Ok(())
}

pub(super) fn assert_launcher_baseline(db: &Connection) -> rusqlite::Result<()> {
    // 单行摘要同时拒绝多余历史和缺失的头版本。
    let version: i32 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let history: (i64, i32, String) =
        db.query_row("SELECT count(*),min(version),min(name) FROM refinery_schema_history", [], |row| row.try_into())?;
    assert_eq!(version, 1);
    assert_eq!((history.0, history.1, history.2.as_str()), (1, 1, "launcher"));
    Ok(())
}
