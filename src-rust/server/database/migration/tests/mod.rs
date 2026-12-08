//! 使用实际迁移清单与 SQLite 验证版本、历史和用户数据。

mod compatibility;
mod managed;

use super::*;

const BASE: (&str, &str) = ("V1__sample.sql", include_str!("fixtures/V1__sample.sql"));
const EXTEND: (&str, &str) = ("V2__extend.sql", include_str!("fixtures/V2__extend.sql"));
// 同一段故障 SQL 分别放在首次建库和已有库升级的故障点。
const BROKEN_SQL: &str = include_str!("fixtures/V3__broken.sql");

fn apply_memory(conn: &mut Connection) -> DatabaseResult<()> {
    apply_catalog(conn, catalog::active()?, (None, true))
}

/// 独立测试清单使用同一解析器与执行器。非幂等 DDL 可暴露任何一次重复执行。
fn apply_files(conn: &mut Connection, files: &[(&str, &str)]) -> DatabaseResult<()> {
    let base = files.iter().position(|file| file.0 == BASE.0).expect("测试缺少基线");
    let releases = files.iter().copied().filter(|file| file.0 != BASE.0).collect::<Vec<_>>();
    let catalog = Catalog::new(&files[base..=base], (&releases, &[]), "生产")?;
    apply_catalog(conn, &catalog, (None, true))
}

/// 直接读取 SQLite 文件头，使版本断言独立于迁移历史表。
fn head(conn: &Connection) -> rusqlite::Result<i32> {
    conn.pragma_query_value(None, "user_version", |row| row.get::<_, i32>(0))
}

/// 首次加载创建基线。第二次启动保留同一条历史记录及原来的执行时间。
#[test]
fn empty_database_applies_the_embedded_baseline_once() -> DatabaseResult<()> {
    let mut conn = Connection::open_in_memory()?;
    apply_memory(&mut conn)?;
    let history = "SELECT count(*), min(applied_on) FROM refinery_schema_history";
    let snapshot = |db: &Connection| db.query_row(history, [], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)));
    let first = snapshot(&conn)?;
    // 比对时间可以识别删除后重新插入的历史行，而不仅是数量相同。
    let catalog = catalog::active()?;
    assert_eq!(first.0 as usize, catalog.fresh().get_migrations().len());
    apply_memory(&mut conn)?;
    let second = snapshot(&conn)?;
    assert_eq!(second, first);
    assert_eq!(head(&conn)?, catalog.target);
    Ok(())
}

/// 修改已应用的 SQL、移除已发布版本或破坏历史字段，都应在执行新版本之前失败。
#[test]
fn rejects_drift_downgrades_and_corrupt_history() -> DatabaseResult<()> {
    let mut conn = Connection::open_in_memory()?;
    apply_files(&mut conn, &[BASE, EXTEND])?;
    let edited = (BASE.0, "SELECT 1;");
    assert!(apply_files(&mut conn, &[edited, EXTEND]).is_err());
    // 缺失发布尾部与篡改不同；旧二进制不得把较新的版本当作可回滚。
    let newer = apply_files(&mut conn, &[BASE]).unwrap_err();
    assert!(newer.to_string().contains("数据库版本较新"), "{newer}");
    for (sql, reason) in [
        ("UPDATE refinery_schema_history SET checksum='?' WHERE version=1", "校验和"),
        ("UPDATE refinery_schema_history SET applied_on='?' WHERE version=1", "时间"),
        ("DELETE FROM refinery_schema_history WHERE version=2", "不一致"),
        ("DELETE FROM refinery_schema_history WHERE version=1", "不连续"),
    ] {
        // 每种破坏使用独立文件状态，检查不能由前一次破坏意外触发。
        let mut damaged = Connection::open_in_memory()?;
        apply_files(&mut damaged, &[BASE, EXTEND])?;
        damaged.execute_batch(sql)?;
        let error = apply_files(&mut damaged, &[BASE, EXTEND]).unwrap_err();
        assert!(error.to_string().contains(reason), "{error}");
    }
    Ok(())
}

/// 失败和提前提交都必须回滚整批待执行版本，包括成功执行过的 ALTER 和历史写入。
#[test]
fn failed_batch_keeps_schema_history_and_data_at_old_version() -> DatabaseResult<()> {
    for (name, sql) in [("V3__broken.sql", BROKEN_SQL), ("V3__early_commit.sql", include_str!("fixtures/V3__early_commit.sql"))] {
        let mut conn = Connection::open_in_memory()?;
        apply_files(&mut conn, &[BASE])?;
        let inserted = conn.execute("INSERT INTO sample(value) VALUES ('kept')", [])?;
        assert_eq!(inserted, 1);
        assert!(apply_files(&mut conn, &[BASE, EXTEND, (name, sql)]).is_err());
        assert_eq!(head(&conn)?, 1);
        // 检查因整批回滚而消失的列，不能仅靠版本号判断结构是否恢复。
        let missing_column = conn.prepare("SELECT note FROM sample").is_err();
        assert!(missing_column);
        let value = conn.query_row("SELECT value FROM sample", [], |row| row.get::<_, String>(0))?;
        assert_eq!(value, "kept");
        // 故障清除后能执行非幂等 DDL，证明先前的结构和登记都已回滚。
        apply_files(&mut conn, &[BASE, EXTEND])?;
    }
    Ok(())
}

/// 空库首次迁移也共用同一个事务。SQL 执行失败时，历史表和业务结构都应撤销。
#[test]
fn failed_first_install_leaves_an_empty_retryable_database() -> DatabaseResult<()> {
    let mut conn = Connection::open_in_memory()?;
    let error = apply_files(&mut conn, &[BASE, ("V2__broken.sql", BROKEN_SQL)]).unwrap_err();
    assert!(error.to_string().contains("missing_table"));
    // 首次建库失败可留下零版本文件，但不能留下任何已创建业务对象。
    let objects = conn.query_row("SELECT count(*) FROM sqlite_schema", [], |row| row.get::<_, i64>(0))?;
    assert_eq!(objects, 0);
    assert_eq!(head(&conn)?, 0);
    apply_files(&mut conn, &[BASE, EXTEND])?;
    assert_eq!(head(&conn)?, 2);
    Ok(())
}

/// 校验和区分 SQL 内容变化，顺序打乱的清单仍按数字版本交给执行器。
#[test]
fn sorts_versioned_files_and_checksums_their_contents() -> DatabaseResult<()> {
    let catalog = Catalog::new(&[BASE], (&[("V3__last.sql", "SELECT 3;"), EXTEND], &[]), "生产")?;
    let ordered = catalog.fresh().get_migrations();
    // 排序不影响文件自身的校验和，单独改变相同名称对应的内容则必须被识别。
    assert_eq!((ordered[0].version(), ordered[1].version()), (1, 2));
    assert_ne!(ordered[0].checksum(), catalog::from_file(BASE.0, "SELECT 0;")?.checksum());
    Ok(())
}

/// 含糊名称、缺失版本和重复版本都不能进入执行阶段。
#[test]
fn rejects_malformed_missing_and_duplicate_versions() {
    let first = ("V1__base.sql", "");
    for name in ["V1__again.sql", "V3__gap.sql", "V02__padded.sql", "U2__late.sql", "V2__bad-name.sql"] {
        assert!(Catalog::new(&[first], (&[(name, "")], &[]), "生产").is_err(), "{name}");
    }
    assert!(Catalog::new(&[], (&[], &[]), "生产").is_err());
}

#[test]
fn production_rejects_a_development_file_even_with_matching_schema() -> DatabaseResult<()> {
    let development = Catalog::new(&[BASE], (&[], &[]), "开发")?;
    let production = Catalog::new(&[BASE], (&[], &[]), "生产")?;
    let mut db = Connection::open_in_memory()?;
    apply_catalog(&mut db, &development, (None, true))?;
    // 即使还没写任何开发 SQL，把活动开发库放进生产目录也不能通过。
    let error = apply_catalog(&mut db, &production, (None, true)).unwrap_err();
    assert!(error.to_string().contains("数据库环境不匹配"));
    assert_eq!(head(&db)?, 1);
    Ok(())
}
