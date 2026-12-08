//! 核验锁内原库与独立打开的副本，不按当前发布版本解释开发库。

use super::{DatabaseError, DatabaseResult, snapshot};
use rusqlite::{Connection, OptionalExtension, Row, types::ValueRef};
use std::fmt::Write as _;

pub(super) fn verify(source: &Connection, candidate: &Connection) -> DatabaseResult<()> {
    for pragma in ["PRAGMA main.user_version", "PRAGMA main.application_id"] {
        require_match(rows_match(source, candidate, pragma), "数据库头与原库不一致")?;
    }
    // 比较历史表、内部表和所有结构定义，不要求 B 树的物理页号一致。
    let schema = "SELECT type,name,tbl_name,sql FROM main.sqlite_schema ORDER BY type,name,tbl_name,sql";
    require_match(rows_match(source, candidate, schema), "数据库结构与原库不一致")?;
    // 先核对定义再读表，左右两边必须使用同一种键和排序规则。
    require_match(tables_match(source, candidate), "无法证明表数据与原库一致")?;
    snapshot::integrity(candidate).map_err(|_| failed("副本的完整性或外键检查失败"))
}

fn failed(reason: &'static str) -> DatabaseError {
    DatabaseError::new("比对备份内容", reason)
}

fn require_match(result: rusqlite::Result<bool>, mismatch: &'static str) -> DatabaseResult<()> {
    match result {
        Ok(true) => Ok(()),
        Ok(false) => Err(failed(mismatch)),
        // SQLite 的原始诊断可能包含来自配置库的标识符或 SQL。
        Err(_) => Err(failed("无法读取数据库内容")),
    }
}

fn tables_match(source: &Connection, candidate: &Connection) -> rusqlite::Result<bool> {
    let mut statement = source.prepare("SELECT name,sql FROM main.sqlite_schema WHERE type='table'")?;
    let mut tables = statement.query([])?;
    while let Some(table) = tables.next()? {
        // 仅从原库选取普通表；完整性检查也可能调用虚拟表模块，故先拒绝虚拟表。
        let ordinary = matches!(table.get_ref(1)?, ValueRef::Text(sql) if sql.starts_with(b"CREATE TABLE "));
        if !ordinary {
            return Ok(false);
        }
        let name: String = table.get(0)?;
        // 无法找到可稳定排序的键时，不能把两个扫描的偶然顺序当作一致。
        let Some(sql) = scan_sql(source, &name)? else {
            return Ok(false);
        };
        if !rows_match(source, candidate, &sql)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn scan_sql(source: &Connection, table: &str) -> rusqlite::Result<Option<String>> {
    let order = primary_key_order(source, table)?;
    let from = format!("FROM main.{} AS t NOT INDEXED ORDER BY", identifier(table));
    if !order.is_empty() {
        return Ok(Some(format!("SELECT t.* {from} {order}")));
    }
    // 三个内置别名都可被同名列遮蔽；无独立主键索引的 INTEGER PRIMARY KEY 才是 rowid 别名。
    let rowid = source
        .query_row(
            "SELECT name FROM (SELECT 'rowid' AS name UNION ALL SELECT '_rowid_' UNION ALL SELECT 'oid')
             WHERE name COLLATE NOCASE NOT IN (SELECT name FROM pragma_table_xinfo(?1,'main'))
             UNION ALL
             SELECT name FROM pragma_table_xinfo(?1,'main') WHERE pk=1 AND type='INTEGER' COLLATE NOCASE
               AND NOT EXISTS (SELECT 1 FROM pragma_index_list(?1,'main') WHERE origin='pk')
             LIMIT 1",
            [table],
            super::super::first_column::<String>,
        )
        .optional()?;
    // rowid 不是 t.* 的一部分，要显式投影以发现身份变化。
    Ok(rowid.map(|name| {
        let key = identifier(&name);
        format!("SELECT t.{key},t.* {from} t.{key}")
    }))
}

fn primary_key_order(source: &Connection, table: &str) -> rusqlite::Result<String> {
    // 对 WITHOUT ROWID 表，index_xinfo 返回存储主键的实际排序规则和方向。
    let mut statement = source.prepare("SELECT name,coll,\"desc\" FROM pragma_index_xinfo(?1,'main') WHERE key=1 ORDER BY seqno")?;
    let mut key = statement.query([table])?;
    let mut order = String::new();
    while let Some(column) = key.next()? {
        let (name, collation, descending): (String, String, bool) = column.try_into()?;
        if !order.is_empty() {
            order.push(',');
        }
        let direction = if descending { "DESC" } else { "ASC" };
        write!(order, "t.{} COLLATE {} {direction}", identifier(&name), identifier(&collation)).expect("写入字符串");
    }
    Ok(order)
}

fn identifier(name: &str) -> String {
    // 表名和排序规则都来自数据库，不得作为未转义的 SQL 片段使用。
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn rows_match(source: &Connection, candidate: &Connection, sql: &str) -> rusqlite::Result<bool> {
    let mut left = source.prepare(sql)?;
    let mut right = candidate.prepare(sql)?;
    let columns = left.column_count();
    if columns != right.column_count() {
        return Ok(false);
    }
    let mut left = left.query([])?;
    let mut right = right.query([])?;
    // 两边都必须耗尽；仅比较共同前缀会漏掉新增或丢失的行。
    loop {
        match (left.next()?, right.next()?) {
            (Some(a), Some(b)) if columns_match(a, b, columns)? => (),
            (None, None) => return Ok(true),
            _ => return Ok(false),
        }
    }
}

fn columns_match(left: &Row<'_>, right: &Row<'_>, columns: usize) -> rusqlite::Result<bool> {
    for column in 0..columns {
        // 比较原始 SQLite 值类型，浮点用位表示，不让显示转换吞掉精度或符号。
        let equal = match (left.get_ref(column)?, right.get_ref(column)?) {
            (ValueRef::Real(x), ValueRef::Real(y)) => x.to_bits() == y.to_bits(),
            (x, y) => x == y,
        };
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests;
