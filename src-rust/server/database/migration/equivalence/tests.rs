//! 用独立连接对照原件与候选，确保实现比较的是备份内容而非连接状态。

use super::{Connection, DatabaseResult, verify};

fn pair(sql: &str) -> DatabaseResult<(Connection, Connection)> {
    let source = Connection::open_in_memory()?;
    let candidate = Connection::open_in_memory()?;
    source.execute_batch(sql)?;
    candidate.execute_batch(sql)?;
    // 反转未排序的扫描，防止两个相同库的默认顺序掩盖排序缺失。
    candidate.execute_batch("PRAGMA reverse_unordered_selects=ON")?;
    Ok((source, candidate))
}

fn rejects(source: &Connection, candidate: &Connection, change: &str) -> DatabaseResult<()> {
    // 每次只注入一种差异，保存点回滚后再尝试下一种。
    candidate.execute_batch("SAVEPOINT changed")?;
    candidate.execute_batch(change)?;
    let error = verify(source, candidate).unwrap_err().to_string();
    assert!(error.contains("比对备份内容"), "{error}");
    // 失败不能依赖上一个用例留下的差异。
    candidate.execute_batch("ROLLBACK TO changed; RELEASE changed")?;
    Ok(())
}

#[test]
fn typed_values_and_hidden_rowids_are_preserved() -> DatabaseResult<()> {
    let (source, candidate) = pair(
        "CREATE TABLE typed(ROWID TEXT, payload ANY) STRICT;
         INSERT INTO typed(_rowid_, ROWID, payload) VALUES
           (-5, 'null', NULL), (2, 'integer', 9007199254740993),
           (3, 'real', 42.0), (10, 'blob', x'00ff'), (20, 'text', CAST(x'00ff' AS TEXT));",
    )?;
    // 严格表的 ANY 保留值类型；同样的显示值或字节并不代表同一种 SQLite 值。
    verify(&source, &candidate)?;
    for change in [
        "UPDATE typed SET payload=x'' WHERE _rowid_=-5",
        "UPDATE typed SET payload=9007199254740992 WHERE _rowid_=2",
        "UPDATE typed SET payload=42 WHERE _rowid_=3",
        "UPDATE typed SET payload=CAST(x'00ff' AS TEXT) WHERE _rowid_=10",
        "UPDATE typed SET _rowid_=4 WHERE _rowid_=3",
    ] {
        rejects(&source, &candidate, change)?;
    }
    Ok(())
}

#[test]
fn without_rowid_keys_and_empty_tables_are_preserved() -> DatabaseResult<()> {
    // 复合存储键同时覆盖自定义排序规则、方向及带引号标识符。
    let (source, candidate) = pair(
        r#"CREATE TABLE "kv""s"("group""name" TEXT, part INTEGER, value BLOB,
                           PRIMARY KEY("group""name" COLLATE NOCASE DESC,part)) WITHOUT ROWID;
           INSERT INTO "kv""s" VALUES ('a',2,x'aa'),('B',1,x'bb'),('A',1,x'cc');
           CREATE TABLE empty(value TEXT);"#,
    )?;
    verify(&source, &candidate)?;
    for change in [
        r#"UPDATE "kv""s" SET "group""name"='b' WHERE part=1 AND "group""name"='B'"#,
        "INSERT INTO empty VALUES ('unexpected')",
        "DROP TABLE empty",
        "CREATE TABLE extra(value TEXT)",
    ] {
        rejects(&source, &candidate, change)?;
    }
    Ok(())
}

#[test]
fn database_header_and_sequence_are_preserved() -> DatabaseResult<()> {
    // 应保留自增序列和版本头，即使它们不属于用户直接查询的业务列。
    let (source, candidate) = pair(
        "PRAGMA user_version=17; PRAGMA application_id=1234;
         CREATE TABLE counter(id INTEGER PRIMARY KEY AUTOINCREMENT, rowid, _rowid_, oid);
         INSERT INTO counter DEFAULT VALUES;",
    )?;
    // 主键别名仍可用于扫描三个内置 rowid 名称都被遮蔽的表。
    verify(&source, &candidate)?;
    for change in ["PRAGMA user_version=18", "PRAGMA application_id=0", "UPDATE sqlite_sequence SET seq=8 WHERE name='counter'"] {
        rejects(&source, &candidate, change)?;
    }
    Ok(())
}
