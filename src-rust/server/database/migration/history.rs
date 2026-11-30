//! 适配 Refinery 的 SQLite 会话。所有查询与脚本都使用外层已经取得写锁的同一个事务。

use super::{DatabaseError, DatabaseResult};
use refinery_core::Migration;
use refinery_core::traits::sync::{Migrate, Query, Transaction};
use rusqlite::{Connection, Row};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

pub(super) struct Session<'a>(pub(super) &'a Connection);

/// 建表、选取待执行版本、历史写入及校验和算法使用 Refinery 的实现。
impl Migrate for Session<'_> {}

impl Transaction for Session<'_> {
    type Error = DatabaseError;

    // Refinery 自身不在此创建内层事务；Session 与 SQLite 写锁的寿命一致。
    fn execute<'a, T: Iterator<Item = &'a str>>(&mut self, mut statements: T) -> DatabaseResult<usize> {
        statements.try_fold(0, |count, sql| {
            // 遇到第一条错误即返回，外层 SQLite 事务负责撤销前面已执行的语句。
            self.0.execute_batch(sql)?;
            Ok(count + 1)
        })
    }
}

/// 历史可被外部工具损坏。时间或校验和格式异常都应成为带版本号的错误。
fn read_record(row: &Row<'_>) -> DatabaseResult<Migration> {
    // 旧文件中的字段可能被手工编辑，不能让日期或摘要的解码 panic。
    let version = row.get(0)?;
    let name: String = row.get(1)?;
    let timestamp: String = row.get(2)?;
    let digest: String = row.get(3)?;
    let applied_on = OffsetDateTime::parse(&timestamp, &Rfc3339);
    let applied_on = applied_on.map_err(|error| DatabaseError::new(format!("V{version} 迁移时间无效"), error))?;
    let checksum = digest.parse::<u64>().map_err(|error| DatabaseError::new(format!("V{version} 迁移校验和无效"), error))?;
    Ok(Migration::applied(version, name, applied_on, checksum))
}

/// 先判定历史表是否确实存在，再交给 Refinery 校验并执行原生迁移。
pub(super) fn applied(db: &Connection) -> DatabaseResult<Vec<Migration>> {
    let present: i32 = db.query_row(
        "SELECT count(*) FROM main.sqlite_schema WHERE name='refinery_schema_history' COLLATE NOCASE",
        [],
        crate::server::database::first_column,
    )?;
    let mut history = Vec::new();
    if present != 0 {
        verify_history_table(db)?;
        let sql = "SELECT version,name,applied_on,checksum FROM main.refinery_schema_history ORDER BY version";
        history = Session(db).query(sql)?;
    }
    check_header(db, &history)?;
    Ok(history)
}

fn verify_history_table(db: &Connection) -> DatabaseResult<()> {
    // 不从同名视图或虚拟表取历史，避免把它们的投影解释为已部署记录。
    let plain: bool = db.query_row(
        "SELECT EXISTS(SELECT 1 FROM main.sqlite_schema WHERE type='table'
         AND name='refinery_schema_history' AND sql GLOB 'CREATE TABLE *')",
        [],
        crate::server::database::first_column,
    )?;
    if !plain {
        return Err(DatabaseError::new("无法确定数据库版本", "迁移历史不是普通表"));
    }
    // 旧 Refinery 版本可使用等价列类型，但历史列和主键必须一致。
    let mut statement = db.prepare("SELECT name,pk,hidden FROM pragma_table_xinfo('refinery_schema_history','main') ORDER BY cid")?;
    let columns = statement.query_map([], |row| row.try_into())?.collect::<rusqlite::Result<Vec<(String, i32, i32)>>>()?;
    let expected = [("version", 1, 0), ("name", 0, 0), ("applied_on", 0, 0), ("checksum", 0, 0)];
    if columns.iter().map(|(name, pk, hidden)| (name.as_str(), *pk, *hidden)).ne(expected) {
        return Err(DatabaseError::new("迁移历史结构不兼容", "历史列或主键与已发布格式不一致"));
    }
    Ok(())
}

fn check_header(db: &Connection, history: &[Migration]) -> DatabaseResult<()> {
    // 文件头不用于决定升级路径，只用于检出历史尾部或整张表被删除。
    let head: i32 = db.pragma_query_value(None, "user_version", crate::server::database::first_column)?;
    let last = history.last().map_or(0, Migration::version);
    if head != last {
        return Err(DatabaseError::new("迁移历史与数据库头不一致", format!("历史为 V{last}，文件头为 V{head}")));
    }
    if history.is_empty() {
        // 即使结构现已清空，非零 schema_version 或 application_id 也不是新库。
        let empty: bool = db.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM main.sqlite_schema)
             AND (SELECT application_id FROM pragma_application_id)=0
             AND (SELECT schema_version FROM pragma_schema_version)=0",
            [],
            crate::server::database::first_column,
        )?;
        if !empty {
            return Err(DatabaseError::new("无法确定数据库版本", "已有结构或标识但没有迁移历史"));
        }
    }
    Ok(())
}

// 此适配器被 Refinery 用于获取前缀；事务管理器在写入前独立核对库头。
impl Query<Vec<Migration>> for Session<'_> {
    fn query(&mut self, sql: &str) -> DatabaseResult<Vec<Migration>> /* 外层约束：user_version = 历史末版 */ {
        let mut statement = self.0.prepare(sql)?;
        let rows = statement.query_and_then([], read_record)?;
        rows.collect()
    }
}
