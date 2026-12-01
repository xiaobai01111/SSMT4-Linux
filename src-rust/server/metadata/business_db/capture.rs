//! 检查使用单个只读事务；兼容旧结构只迁移 SQLite Backup 保存的私有副本。

use super::{
    DATABASE_FILE, Group, Item, KEY, KIND, Path, directory, group, identified,
    publication::FILES,
    schema_value,
    source::{contention, diagnostic, migrated_view, readonly, version},
};
use crate::server::database;
use crate::server::metadata::{Snapshot, configuration, directory_imports, history, installs, personal, rebuild::Origin};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{ffi::OsStr, fs::File, io, os::unix::fs::MetadataExt};

struct Capture<'a> {
    // 人工还原所需的现场指纹取配置卷；数据卷只用来核对安装和历史证据。
    data: &'a Path,
    config: &'a Path,
    root: File,
}

fn witness(root: &File) -> io::Result<String> {
    let mut hash = Sha256::new();
    // 同名数据库放在另一目录或卷不代表同一待核验现场。
    let metadata = root.metadata()?;
    hash.update(metadata.dev().to_le_bytes());
    hash.update(metadata.ino().to_le_bytes());
    // WAL 可能包含已提交但未 checkpoint 的值；SHM 只是可重建的共享索引。
    for name in FILES.into_iter().filter(|name| !name.ends_with("-shm")) {
        hash.update(name.as_bytes());
        let content = configuration::file_witness(root, OsStr::new(name))?;
        if let Some(content) = content {
            hash.update(content.as_bytes());
        }
    }
    Ok(crate::checksum::hex(hash.finalize()))
}

fn report(snapshot: &mut Snapshot, mut reason: String, root: Option<&File>) {
    // 无法完整取指纹时仍报告错误，不能拿不完整的指纹允许替换。
    let key = (KIND.to_owned(), KEY.to_owned());
    match root.map(witness).transpose() {
        Ok(Some(hash)) => {
            snapshot.witnesses.insert(key.clone(), hash);
        }
        Ok(None) => {}
        Err(error) => {
            reason.push_str("；无法完整核对原件：");
            reason.push_str(&diagnostic(&error));
        }
    }
    snapshot.issues.push((key.0, key.1, reason));
}

pub(in crate::server::metadata) fn capture(data: &Path, config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    // 缺少配置根不初始化磁盘；不可读的根则作为数据库问题上报。
    let root = match directory(config) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            report(snapshot, diagnostic(&error), None);
            return Ok(());
        }
    };
    Capture { data, config, root }.check(snapshot)
}

impl Capture<'_> {
    fn check(&self, snapshot: &mut Snapshot) -> io::Result<()> {
        let files = match group(&self.root) {
            Ok(files) => files,
            Err(error) => {
                report(snapshot, diagnostic(&error), Some(&self.root));
                return Ok(());
            }
        };
        if no_main(&files) {
            // 孤立日志不是可打开的库，旧式配置投影仍可独立检查。
            report_orphan(&files, &self.root, snapshot);
            if files[1..].iter().all(Option::is_none) {
                missing(snapshot, &self.root, self.data)?;
            }
            return personal::capture_legacy(self.config, None, snapshot);
        }
        let result = self.read_committed(snapshot);
        self.report_read(result, snapshot)
    }

    fn report_read(&self, result: io::Result<()>, snapshot: &mut Snapshot) -> io::Result<()> {
        let Err(error) = result else {
            return Ok(());
        };
        if contention(&error) {
            // 其他会话正提交时只推迟本域，不能把竞争写入判成损坏。
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "其他会话正在写入，当前无法核对业务数据库"));
        }
        // 旧库只提示手动重建，不签发覆盖原件所需的指纹。
        let root = (error.kind() != io::ErrorKind::Unsupported).then_some(&self.root);
        report(snapshot, diagnostic(&error), root);
        Ok(())
    }

    fn read_committed(&self, snapshot: &mut Snapshot) -> io::Result<()> {
        let db = readonly(&self.config.join(DATABASE_FILE))?;
        // SQLite 可能已写文件头却从未初始化；缺少 schema 项不等于一份可信空库。
        let blank_header = "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema) \
            AND (SELECT user_version FROM pragma_user_version)=0 \
            AND (SELECT application_id FROM pragma_application_id)=0";
        let empty: bool = db.query_row(blank_header, [], database::first_column).map_err(super::sql)?;
        if empty {
            missing(snapshot, &self.root, self.data)?;
            return personal::capture_legacy(self.config, None, snapshot);
        }
        // 结构核验失败时仅展示可验证的独立记录，不建立 schema 可信头。
        let source_version = match version(&db) {
            Ok(version) => version,
            Err(error) => return self.incompatible(&db, error, snapshot),
        };
        identified(self.config, &self.root)?;
        if source_version == database::current_version() {
            // 当前库直接投影原事务，避免迁移副本掩盖现有的业务值。
            return project((self.data, self.config), &db, snapshot);
        }
        migrated_view(&db, |reading| project((self.data, self.config), reading, snapshot))
    }

    fn incompatible(&self, db: &Connection, error: io::Error, snapshot: &mut Snapshot) -> io::Result<()> {
        if error.kind() == io::ErrorKind::Unsupported {
            if !database::pre_refactor(db).map_err(io::Error::other)? {
                snapshot.rebuild = Some(Origin::Blocked(diagnostic(&error)));
                return Err(error);
            }
            // 只在私有副本解释已冻结的旧历史，不向原库补写历史、表或事务。
            let legacy = self.legacy_rows(db, snapshot);
            snapshot.rebuild = Some(legacy.err().map_or(Origin::Known, |e| Origin::Blocked(e.to_string())));
            report(snapshot, "已识别重构前的数据库；请预览并确认重建新库".into(), Some(&self.root));
            return Ok(());
        }
        personal::capture_readable(db, snapshot);
        // 已知历史但局部损坏时，只读取定义仍完全吻合的登记表，不执行源库提供的迁移。
        if let Ok(version) = database::verify_history(db)
            && database::known_table(db, version, directory_imports::KIND).map_err(io::Error::other)?
        {
            directory_imports::capture(self.data, db, snapshot)?;
        }
        let authorized = super::source::settled(db).and_then(|()| disk_settled(self.data, Some(db)));
        snapshot.rebuild = Some(authorized.err().map_or(Origin::Readable, |e| Origin::Blocked(e.to_string())));
        Err(error)
    }

    fn legacy_rows(&self, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let stage = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir()?;
        let path = stage.path().join(DATABASE_FILE);
        database::stage_pre_refactor(db, &path).map_err(io::Error::other)?;
        let copy = readonly(&path)?;
        disk_settled(self.data, Some(&copy))?;
        project_rows((self.data, self.config), &copy, snapshot)
    }
}

pub(super) fn before_publication((data, config): (&Path, &Path), writer: Option<&Connection>) -> io::Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    // 当前库从写事务回读；坏库和空库则复用报告对见证和缺失的判定。
    match writer {
        Some(db) => project((data, config), db, &mut snapshot)?,
        None => capture(data, config, &mut snapshot)?,
    }
    Ok(snapshot)
}

fn disk_settled(data: &Path, db: Option<&Connection>) -> io::Result<()> {
    // 即使主库丢失，磁盘上的下载请求仍可能独立持有工作区。
    crate::server::download::check_moving_targets(&data.join("cache"), db, |_| true)
}

fn missing(snapshot: &mut Snapshot, root: &File, data: &Path) -> io::Result<()> {
    let guard = disk_settled(data, None);
    snapshot.rebuild = Some(guard.err().map_or(Origin::Missing, |e| Origin::Blocked(e.to_string())));
    snapshot.witnesses.insert((KIND.into(), KEY.into()), witness(root)?);
    Ok(())
}

fn project_rows((data, config): (&Path, &Path), db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    personal::capture_db(config, db, snapshot)?;
    installs::capture_db(data, db, snapshot)?;
    directory_imports::capture(data, db, snapshot)?;
    history::capture_db(data, db, snapshot)
}

pub(in crate::server::metadata) fn candidate((data, config): (&Path, &Path), path: &Path) -> io::Result<Snapshot> {
    let db = readonly(path)?;
    if version(&db)? != database::current_version() {
        return Err(super::invalid("暂存数据库不是当前结构"));
    }
    disk_settled(data, Some(&db))?;
    let mut snapshot = Snapshot::default();
    project((data, config), &db, &mut snapshot)?;
    // 稳定键上的源错误不能变成一份缺行但完整性检查通过的候选；凭据角色不是源错误。
    if let Some((_, _, reason)) = snapshot.issues.iter().find(|(kind, _, _)| super::is_kind(kind) || history::is_kind(kind)) {
        return Err(super::invalid(reason));
    }
    Ok(snapshot)
}

fn project(roots: (&Path, &Path), db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    // 只有各业务投影均完成，才发布代表当前结构通过核验的 schema 项。
    project_rows(roots, db, snapshot)?;
    snapshot.items.push(Item { kind: KIND.into(), key: KEY.into(), value: schema_value() });
    Ok(())
}

fn no_main(files: &Group) -> bool {
    // 文件为空且没有日志时不能证明库存在；有日志时必须检查整组。
    match files[0] {
        None => true,
        Some(main) => main.size == 0 && files[1..].iter().all(Option::is_none),
    }
}

fn report_orphan(files: &Group, root: &File, snapshot: &mut Snapshot) {
    // 只有 SQLite 日志不能建立可信库，仍可独立读取旧版文件配置。
    if let Some(index) = files[1..].iter().position(Option::is_some) {
        report(snapshot, format!("发现 SQLite 日志 {}，缺少可核验的主库，请离线核对", FILES[index + 1]), Some(root));
    }
}
