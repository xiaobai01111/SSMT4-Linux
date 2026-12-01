//! 从嵌入的迁移路径构建参考结构，不执行活动数据库中的定义。

use super::{DatabaseError, DatabaseResult, catalog::Catalog, guarded, run_scripts};
use refinery_core::{Migration, Runner};
use rusqlite::{Connection, OptionalExtension};

pub(super) type Schema = Vec<(String, String, String, String)>;

// 对照发布对象的真实定义：约束、索引和触发器漂移不能靠版本号识别。
pub(super) fn schema(db: &Connection) -> DatabaseResult<Schema> {
    let mut statement = db.prepare(
        "SELECT type,name,tbl_name,sql FROM main.sqlite_schema
         WHERE name NOT GLOB 'sqlite_*'
           AND NOT(type='table' AND name='refinery_schema_history')
         ORDER BY type,name",
    )?;
    let rows = statement.query_map([], |row| row.try_into())?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn reference(migrations: &[Migration]) -> DatabaseResult<Connection> {
    // 不从真实用户库导出 Schema，参考值不能被外部编辑影响。
    let mut db = Connection::open_in_memory()?;
    db.pragma_update(None, "foreign_keys", true)?;
    // 参考库也开启外键约束，避免参照路径接受活动库不能提交的操作。
    let runner = Runner::new(migrations).set_grouped(true);
    guarded(&mut db, |tx| run_scripts(tx, &runner), |_, _| Ok(()))?;
    Ok(db)
}

fn reference_schema(migrations: &[Migration]) -> DatabaseResult<Schema> {
    // 引用的期望结构来自空库，不会继承现有数据中夹带的视图或触发器。
    schema(&reference(migrations)?)
}

impl Catalog {
    fn expected(&self, version: i32, check: impl FnOnce(&Schema) -> bool) -> DatabaseResult<bool> {
        // 旧版本核对比较到该版本为止，不能拿目标结构验证升级前的库。
        let migrations = self.reference_route(version).get_migrations();
        let end = migrations.partition_point(|item| item.version() <= version);
        if version != self.target {
            return Ok(check(&reference_schema(&migrations[..end])?));
        }
        // 当前版本的结构在同一进程只重放一次；迁移不能缓存活动库的结构。
        let expected = self.reference.get_or_init(|| reference_schema(&migrations[..end]));
        expected.as_ref().map(check).map_err(|error| DatabaseError::new("校验发布结构", error.to_string()))
    }

    pub(super) fn verify(&self, db: &Connection, version: i32) -> DatabaseResult<()> {
        self.verify_structure(db, version)?;
        integrity(db)
    }

    pub(super) fn verify_structure(&self, db: &Connection, version: i32) -> DatabaseResult<()> {
        let actual = schema(db)?;
        if !self.expected(version, |expected| *expected == actual)? {
            return Err(DatabaseError::new("数据库结构不兼容", "业务表、索引或触发器与迁移定义不一致"));
        }
        Ok(())
    }

    // 个人记录恢复可验证单表，整库仍需通过另外的结构及完整性检查。
    pub(super) fn known_table(&self, db: &Connection, version: i32, name: &str) -> DatabaseResult<bool> {
        // 恢复只读取有明确发布定义的列；同名视图不能替代正式表。
        let lookup = "SELECT sql FROM main.sqlite_schema WHERE type='table' AND name=?1";
        let actual = db.query_row(lookup, [name], super::super::first_column::<String>);
        let Some(actual) = actual.optional()? else {
            return Ok(false);
        };
        self.expected(version, |expected| {
            expected.iter().any(|(kind, table, _, definition)| kind == "table" && table == name && *definition == actual)
        })
    }
}

pub(super) fn integrity(db: &Connection) -> DatabaseResult<()> {
    let first = super::super::first_column;
    let integrity: String = db.query_row("PRAGMA main.integrity_check", [], first)?;
    if integrity != "ok" {
        return Err(DatabaseError::new("数据库损坏", "完整性校验未通过"));
    }
    // 完整性检查不覆盖外键；不把行值或关键信息写入日志。
    let mut check = db.prepare("PRAGMA main.foreign_key_check")?;
    let mut violations = check.query([])?;
    if violations.next()?.is_some() {
        return Err(DatabaseError::new("数据库损坏", "外键校验未通过"));
    }
    Ok(())
}
