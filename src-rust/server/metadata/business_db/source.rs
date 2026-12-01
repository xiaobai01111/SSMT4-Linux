//! 业务库打开方式与损坏判定；锁冲突、权限异常和设备错误都不允许触发替换。

use super::{DATABASE_FILE, Mark, invalid, sql};
use crate::server::{database, filesystem::locations::backup_sqlite_snapshot};
use rusqlite::{Connection, ErrorCode, OpenFlags, OptionalExtension};
use std::{error::Error, fs::Permissions, io, os::unix::fs::PermissionsExt, path::Path};

fn sqlite(path: &Path, open: OpenFlags, begin: &str) -> io::Result<Connection> {
    let db = Connection::open_with_flags(path, open | OpenFlags::SQLITE_OPEN_NOFOLLOW).map_err(sql)?;
    // 扫描不等待另一个会话；不信任磁盘上的函数、触发器和视图定义。
    db.busy_timeout(std::time::Duration::ZERO).map_err(sql)?;
    db.pragma_update(None, "trusted_schema", false).map_err(sql)?;
    db.pragma_update(None, "foreign_keys", true).map_err(sql)?;
    let started = db.execute_batch(begin);
    started.map_err(sql)?;
    Ok(db)
}

pub(super) fn readonly(path: &Path) -> io::Result<Connection> {
    // 延迟事务在首个查询建立包含已提交 WAL 的快照。
    sqlite(path, OpenFlags::SQLITE_OPEN_READ_ONLY, "BEGIN DEFERRED")
}

fn reject_unmigrated_tasks(db: &Connection) -> io::Result<()> {
    // 只检查对象类型和有无行，不从损坏结构解释任何任务字段。
    let lookup = "SELECT type FROM pragma_table_list WHERE schema='main' AND name='download_tasks' COLLATE NOCASE";
    let table = db.query_row(lookup, [], database::first_column::<String>).optional();
    let kind = match table {
        // 完全不能打开的原件仍由替换清单保全；这里没有可读的 SQLite 任务。
        Err(error) if error.sqlite_error_code() == Some(ErrorCode::NotADatabase) => return Ok(()),
        table => table.map_err(sql)?,
    };
    let Some(kind) = kind else {
        return Ok(());
    };
    // 活动任务单独复制不能保全计划或缓存归属；只检查普通表确实为空。
    let rows = "SELECT EXISTS(SELECT 1 FROM main.download_tasks)";
    if kind == "table" && matches!(db.query_row(rows, [], database::first_column::<bool>), Ok(false)) {
        return Ok(());
    }
    Err(invalid("原库的下载任务及关联状态无法安全迁移，请先离线修复业务库"))
}

// 结构已部分损坏时，缺表和不可读不能解释为“没有任务”。只有当时版本的真实表可作证明。
pub(super) fn settled(db: &Connection) -> io::Result<()> {
    let version = database::verify_history(db).map_err(io::Error::other)?;
    const WORK: &[(&str, &str, usize)] = &[
        ("download_tasks", "1", 1),
        ("remote_mod_jobs", "1", 1),
        ("game_removals", "1", 1),
        ("game_retirements", "done=0", 1),
        ("game_installed_metadata", "stage_name IS NOT NULL", 1),
        ("game_maintenance_runs", "json_extract(report,'$.phase')='running'", 1),
        ("game_directory_updates", "(current=1 OR publishing=1) AND phase IN ('checking','ready','applying','interrupted')", 3),
    ];
    for &(table, condition, since) in WORK.iter().filter(|entry| entry.2 <= version) {
        if !database::known_table(db, version, table).map_err(io::Error::other)? {
            return Err(invalid(format!("不能核验 V{since} 起的 {table} 任务记录；原库保留")));
        }
        // 表名和谓词全部来自上方固定清单，不执行数据库提供的 SQL。
        let query = format!("SELECT EXISTS(SELECT 1 FROM {table} WHERE {condition})");
        if db.query_row(&query, [], database::first_column::<bool>).map_err(sql)? {
            return Err(invalid(format!("{table} 仍有未结任务，不能切换数据库")));
        }
    }
    Ok(())
}

pub(super) fn writer(path: &Path) -> io::Result<Connection> {
    // 合并不重新打开只读句柄充当写者；发生竞争时由 SQLite 明确拒绝。
    // 提前锁住活动库，预检、保全和逐行合并之前不能有新提交插入。
    sqlite(path, OpenFlags::SQLITE_OPEN_READ_WRITE, "BEGIN IMMEDIATE")
}

pub(super) fn version(db: &Connection) -> io::Result<usize> {
    database::verify_snapshot(db).map_err(|error| {
        // 退役基线需手动移开，不作为可原地替换的损坏库处理。
        let kind = error.source().and_then(|cause| cause.downcast_ref::<io::Error>()).map_or(io::ErrorKind::InvalidData, io::Error::kind);
        io::Error::new(kind, error)
    })
}

pub(super) fn migrated_view(db: &Connection, project: impl FnOnce(&Connection) -> io::Result<()>) -> io::Result<()> {
    // 使用同一个已核验的读事务备份；不能另开连接读到另一提交代次。
    let temporary = tempfile::Builder::new().permissions(Permissions::from_mode(0o700)).tempdir()?;
    let copy = temporary.path().join(DATABASE_FILE);
    backup_sqlite_snapshot(db, &copy).map_err(sql)?;
    let migrated = database::Database::open_at(&copy).map_err(io::Error::other)?;
    migrated.read_connection().map_err(io::Error::other).and_then(|reading| {
        version(reading)?;
        project(reading)
    })
}

fn sqlite_code(error: &(dyn Error + 'static)) -> Option<ErrorCode> {
    if let Some(error) = error.downcast_ref::<rusqlite::Error>() {
        return error.sqlite_error_code();
    }
    // io::Error::source 可能直接越过内层错误本身，先显式取它所包的原因。
    if let Some(error) = error.downcast_ref::<io::Error>() {
        return error.get_ref().and_then(|cause| sqlite_code(cause));
    }
    error.source().and_then(sqlite_code)
}

pub(super) fn contention(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || matches!(sqlite_code(error), Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked))
}

pub(super) fn diagnostic(error: &io::Error) -> String {
    match sqlite_code(error) {
        Some(code) => format!("{DATABASE_FILE}: SQLite {code:?}"),
        // 迁移层只描述固定角色、版本及已发布名称；其他错误不显示私有路径。
        None if error.get_ref().is_some_and(|cause| cause.is::<database::DatabaseError>()) => format!("{DATABASE_FILE}: {error}"),
        None => format!("{DATABASE_FILE}: {}", error.kind()),
    }
}

fn safe_rebuild(error: &io::Error) -> bool {
    match sqlite_code(error) {
        Some(code) => matches!(code, ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase),
        None => error.kind() == io::ErrorKind::InvalidData,
    }
}

pub(super) enum Source {
    Absent,
    Current(Mark),
    Earlier(Connection),
    PreRefactor(Connection),
    Damaged(Option<Connection>),
}

impl Source {
    pub(super) fn inspect(path: &Path, main: Option<Mark>, rebuild: bool) -> io::Result<Self> {
        let Some(main) = main else {
            return Ok(Self::Absent);
        };
        let reader = match readonly(path) {
            Ok(reader) => reader,
            Err(error) if safe_rebuild(&error) => return Ok(Self::Damaged(None)),
            Err(error) => return Err(invalid(diagnostic(&error))),
        };
        // 能打开不等于健康：合法旧版保留整库内容供正常迁移，坏库只迁出可验证的行。
        if rebuild && database::pre_refactor(&reader).map_err(io::Error::other)? {
            return Ok(Self::PreRefactor(reader));
        }
        Self::classify(reader, main)
    }

    pub(super) fn replacement_base(self, path: &Path) -> io::Result<Option<Connection>> {
        match self {
            // 已发布的旧结构可整库迁移，不能把它当作逐行重建。
            Self::Earlier(reader) => {
                backup_sqlite_snapshot(&reader, path).map_err(sql)?;
                Ok(None)
            }
            Self::PreRefactor(reader) => {
                database::stage_pre_refactor(&reader, path).map_err(io::Error::other)?;
                Ok(None)
            }
            Self::Damaged(reader) => {
                reader.as_ref().map(reject_unmigrated_tasks).transpose()?;
                Ok(reader)
            }
            Self::Absent => Ok(None),
            Self::Current(_) => unreachable!("当前格式通过原事务合并"),
        }
    }

    fn classify(reader: Connection, main: Mark) -> io::Result<Self> {
        match version(&reader) {
            Ok(v) if v == database::current_version() => Ok(Self::Current(main)),
            Ok(_) => Ok(Self::Earlier(reader)),
            Err(error) if safe_rebuild(&error) => Ok(Self::Damaged(Some(reader))),
            Err(error) => Err(invalid(diagnostic(&error))),
        }
    }
}
