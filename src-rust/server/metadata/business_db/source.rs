//! 业务库打开方式与损坏判定；锁冲突、权限异常和设备错误都不允许触发替换。

use super::{DATABASE_FILE, Mark, database_io, invalid, sql};
use crate::server::{
    database::{self, PinnedConnection},
    metadata::storage_kind,
};
use rusqlite::{Connection, ErrorCode, OptionalExtension};
use std::{
    error::Error,
    ffi::OsStr,
    fs::{File, Permissions},
    io,
    os::unix::fs::PermissionsExt,
    path::Path,
};

fn sqlite(db: PinnedConnection, begin: &str) -> io::Result<PinnedConnection> {
    // 扫描不等待另一个会话；不信任磁盘上的函数、触发器和视图定义。
    db.pragma_update(None, "trusted_schema", false).map_err(sql)?;
    db.pragma_update(None, "foreign_keys", true).map_err(sql)?;
    db.execute_batch(begin).map_err(sql)?;
    Ok(db)
}

pub(super) fn readonly(root: &File, name: &OsStr) -> io::Result<PinnedConnection> {
    // 延迟事务在首个查询建立包含已提交 WAL 的快照。
    sqlite(database::open_snapshot_in(root, name).map_err(database_io)?, "BEGIN DEFERRED")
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

pub(super) fn writer(root: &File) -> io::Result<PinnedConnection> {
    // 合并不重新打开只读句柄充当写者；写锁覆盖预检、保全和逐行合并。
    let db = database::open_existing_in(root, DATABASE_FILE.as_ref()).map_err(database_io)?;
    sqlite(db, "BEGIN IMMEDIATE")
}

pub(super) fn version(db: &Connection) -> io::Result<usize> {
    database::verify_snapshot(db).map_err(|error| {
        // 退役基线需手动移开，不作为可原地替换的损坏库处理。
        let kind = storage_kind(&error)
            .or_else(|| error.source().and_then(|cause| cause.downcast_ref::<io::Error>()).map(io::Error::kind))
            .unwrap_or(io::ErrorKind::InvalidData);
        io::Error::new(kind, error)
    })
}

pub(super) fn migrated_view(db: &Connection, project: impl FnOnce(&Connection) -> io::Result<()>) -> io::Result<()> {
    // 使用同一个已核验的读事务备份；不能另开连接读到另一提交代次。
    let temporary = tempfile::Builder::new().permissions(Permissions::from_mode(0o700)).tempdir()?;
    let root = File::open(temporary.path())?;
    database::backup_snapshot_in(db, &root, DATABASE_FILE.as_ref()).map_err(io::Error::other)?;
    let migrated = database::Database::open_named_in(&root, DATABASE_FILE.as_ref()).map_err(io::Error::other)?;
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

pub(super) fn unreadable(error: &io::Error) -> bool {
    sqlite_code(error) == Some(ErrorCode::NotADatabase)
}

// 只有明确判定为损坏的原件进入坏库分支，无法访问不等于可替换。
pub(super) enum Source {
    Absent,
    Current(Mark),
    Earlier(PinnedConnection),
    PreRefactor(PinnedConnection),
    Damaged(Option<PinnedConnection>),
}

impl Source {
    pub(super) fn inspect(root: &File, main: Option<Mark>, rebuild: bool) -> io::Result<Self> {
        let Some(main) = main else {
            return Ok(Self::Absent);
        };
        let reader = match readonly(root, DATABASE_FILE.as_ref()) {
            Ok(reader) => reader,
            Err(error) => return Self::damaged(None, error),
        };
        Self::classify(reader, main, rebuild)
    }

    pub(super) fn replacement_base(self, root: &File, name: &OsStr) -> io::Result<Option<PinnedConnection>> {
        match self {
            // 已发布的旧结构可整库迁移，不能把它当作逐行重建。
            Self::Earlier(reader) => {
                database::backup_snapshot_in(&reader, root, name).map_err(database_io)?;
                Ok(None)
            }
            Self::PreRefactor(reader) => {
                database::stage_pre_refactor_in(&reader, root, name).map_err(database_io)?;
                Ok(None)
            }
            Self::Damaged(reader) => {
                // 有可读坏库时还须确认没有会因切换而遗失的未迁移任务。
                reader.as_deref().map(reject_unmigrated_tasks).transpose()?;
                Ok(reader)
            }
            Self::Absent => Ok(None),
            Self::Current(_) => unreachable!("当前格式通过原事务合并"),
        }
    }

    fn classify(reader: PinnedConnection, main: Mark, rebuild: bool) -> io::Result<Self> {
        match version(&reader) {
            Ok(v) if v == database::current_version() && !rebuild => Ok(Self::Current(main)),
            Ok(_) => Ok(Self::Earlier(reader)),
            Err(error)
                if rebuild
                    && error.kind() == io::ErrorKind::Unsupported
                    && database::pre_refactor(&reader).map_err(io::Error::other)? =>
            {
                Ok(Self::PreRefactor(reader))
            }
            Err(error) => Self::damaged(Some(reader), error),
        }
    }

    fn damaged(reader: Option<PinnedConnection>, error: io::Error) -> io::Result<Self> {
        if safe_rebuild(&error) {
            return Ok(Self::Damaged(reader));
        }
        // 磁盘满和配额不足交给上层区分；其他拒绝只返回可公开的诊断。
        if matches!(error.kind(), io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded) {
            return Err(error);
        }
        Err(invalid(diagnostic(&error)))
    }
}

pub(super) fn carry_registrations(db: (&Connection, &Connection), data: &Path, items: &[super::Item]) -> io::Result<()> {
    use crate::server::{game_install::installed_metadata::recovery as game, proton::installation_recovery as component};
    // 只携带投影时已核对发布证据的现有登记，不借此建立可信头。
    for item in items {
        match item.kind.as_str() {
            game::KIND => carry_game(db, &item.key)?,
            component::KIND => carry_component(db, &item.key)?,
            _ => (),
        }
    }
    // 原安装先进入候选，关联仍须验证同一任务和外部现场。
    items.iter().filter(|item| item.kind == super::directory_imports::KIND).try_for_each(|item| carry_import(db.1, data, item))
}

fn carry_game(db: (&Connection, &Connection), key: &str) -> io::Result<()> {
    let (game, job) = key.split_once('/').ok_or_else(|| invalid("原游戏任务键无效"))?;
    let job = job.parse::<i64>().map_err(io::Error::other)?;
    // 源投影已经验证此安装与原件匹配；只借用该任务对应的两行。
    carry_row(
        db,
        (
            "SELECT * FROM game_installations WHERE game_id=?1 AND job_id=?2",
            "INSERT INTO game_installations VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?)",
        ),
        rusqlite::params![game, job],
    )?;
    carry_row(
        db,
        ("SELECT * FROM game_installed_metadata WHERE job_id=?1", "INSERT INTO game_installed_metadata VALUES (?,?,?,?,?,?,?,?,?)"),
        [job],
    )?;
    // 只补原结算证明，不重放历史触发器或活动任务。
    let proof = db.1.execute("INSERT INTO game_installation_proofs(job_id) VALUES (?1)", [job]);
    proof.map(drop).map_err(sql)
}

fn carry_component(db: (&Connection, &Connection), key: &str) -> io::Result<()> {
    // 组件必须引用其已核验的类别和原发行 ID，不从目录名重新识别归属。
    let (kind, release) = key.split_once('/').ok_or_else(|| invalid("原组件键无效"))?;
    carry_row(
        db,
        (
            "SELECT * FROM managed_installations WHERE kind=?1 AND release_id=?2",
            "INSERT INTO managed_installations VALUES (?,?,?,?,?,?,?,?,?,?,?)",
        ),
        [kind, release],
    )
}

fn carry_import(target: &Connection, data: &Path, item: &super::Item) -> io::Result<()> {
    // 项目离线时只留在未修改的原件；目标写入失败仍中止暂存。
    if super::directory_imports::preflight(data, item).is_err() {
        return Ok(());
    }
    target.execute_batch("SAVEPOINT carry_import").map_err(sql)?;
    if let Err(error) = super::directory_imports::restore(data, target, item) {
        // 防止写后核验失败留下半条关联；其余可核验项仍可携带。
        if super::directory_imports::reason_key(&error).is_none()
            && !matches!(error.kind(), io::ErrorKind::InvalidData | io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied)
        {
            return Err(error);
        }
        target.execute_batch("ROLLBACK TO carry_import").map_err(sql)?;
    }
    target.execute_batch("RELEASE carry_import").map_err(sql)
}

fn carry_row((source, target): (&Connection, &Connection), (lookup, insert): (&str, &str), key: impl rusqlite::Params) -> io::Result<()> {
    // 源表已与嵌入定义比对；逐字段借用 SQLite 原值，内联校验 BLOB 不需要复制到 Rust。
    let mut lookup = source.prepare(lookup).map_err(sql)?;
    let mut insert = target.prepare(insert).map_err(sql)?;
    let mut rows = lookup.query(key).map_err(sql)?;
    let row = rows.next().map_err(sql)?.ok_or_else(|| invalid("准备期间原登记已改变"))?;
    for col in 0..insert.parameter_count() {
        let value = rusqlite::types::ToSqlOutput::Borrowed(row.get_ref(col).map_err(sql)?);
        insert.raw_bind_parameter(col + 1, value).map_err(sql)?;
    }
    insert.raw_execute().map(drop).map_err(sql)
}
