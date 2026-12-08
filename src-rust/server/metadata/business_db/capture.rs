//! 检查使用单个只读事务；兼容旧结构只迁移 SQLite Backup 保存的私有副本。

use super::{
    DATABASE_FILE, Group, Item, KEY, KIND, MainFile, Path, directory, group, identified,
    publication::FILES,
    read_commit, schema_value,
    source::{contention, diagnostic, migrated_view, readonly, unreadable, version},
    verify_merge,
};
use crate::server::database;
use crate::server::metadata::{Snapshot, configuration, directory_imports, installs, personal, rebuild::Origin};
use crate::server::{game_install::installed_metadata::recovery as game, proton::installation_recovery as component};
use rusqlite::Connection;
use sha2::{Digest, Sha256};
use std::{ffi::OsStr, fs::File, io, os::unix::fs::MetadataExt};

struct Capture<'a> {
    // 人工还原所需的现场指纹取配置卷；数据卷用来核对安装证据。
    data: &'a Path,
    config: &'a Path,
    root: &'a File,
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

fn reset_witness(root: &File) -> io::Result<String> {
    let [main, wal, _, journal] = group(root)?;
    // 持有 SQLite 写事务时不能另开再关主库描述符；SHM 和空 WAL 不含已提交值。
    // 真正替换时，发布清单仍会另外验证整组原件的字节摘要。
    let state = (super::identity(root)?, main, wal.filter(|mark| mark.size != 0), journal);
    Ok(crate::server::metadata::objects::digest(&serde_json::to_vec(&state)?))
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

pub(in crate::server::metadata) fn capture((data, config): (&Path, &Path), root: &File, snapshot: &mut Snapshot) -> io::Result<()> {
    Capture { data, config, root }.check(snapshot)
}

impl Capture<'_> {
    fn check(&self, snapshot: &mut Snapshot) -> io::Result<()> {
        let files = match group(self.root) {
            Ok(files) => files,
            Err(error) => {
                report(snapshot, diagnostic(&error), Some(self.root));
                return Ok(());
            }
        };
        // 文件为空且没有日志时不能证明库存在；有日志时必须检查整组。
        let Some(mark) = files[0].filter(|main| main.size != 0 || files[1..].iter().any(Option::is_some)) else {
            // 孤立日志不是可打开的库，旧式配置投影仍可独立检查。
            report_orphan(&files, self.root, snapshot);
            if files[1..].iter().all(Option::is_none) {
                missing(snapshot, self.root, self.data)?;
            }
            return personal::capture_legacy(self.root, None, snapshot);
        };
        let main = MainFile::inspect(self.root, mark)?;
        let result = self.read_committed(&files, snapshot, main);
        self.report_read(result, &files, snapshot)
    }

    fn report_read(&self, result: io::Result<()>, files: &Group, snapshot: &mut Snapshot) -> io::Result<()> {
        let Err(error) = result else {
            return Ok(());
        };
        if contention(&error) {
            // 其他会话正提交时只推迟本域，不能把竞争写入判成损坏。
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "其他会话正在写入，当前无法核对业务数据库"));
        }
        // 不能解释为 SQLite 的原件可整组保全，但随附日志可能含有尚未核对的提交。
        if unreadable(&error) && files[1..].iter().all(Option::is_none) {
            let guard = disk_settled(self.data, None);
            snapshot.rebuild = Some(guard.err().map_or(Origin::Unreadable, |e| Origin::Blocked(e.to_string())));
            if let Err(error) = personal::capture_legacy(self.root, None, snapshot) {
                snapshot.issues.push(("game_launch_profiles".into(), "*".into(), error.to_string()));
            }
        } else if snapshot.rebuild.is_none() {
            snapshot.rebuild = Some(Origin::Blocked(diagnostic(&error)));
        }
        let root = (error.kind() != io::ErrorKind::Unsupported).then_some(self.root);
        report(snapshot, diagnostic(&error), root);
        Ok(())
    }

    fn read_committed(&self, files: &Group, snapshot: &mut Snapshot, main: MainFile) -> io::Result<()> {
        let db = readonly(self.root, DATABASE_FILE.as_ref())?;
        // SQLite 可能已写文件头却从未初始化；缺少 schema 项不等于一份可信空库。
        let blank_header = "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema) \
            AND (SELECT user_version FROM pragma_user_version)=0 \
            AND (SELECT application_id FROM pragma_application_id)=0";
        let empty: bool = db.query_row(blank_header, [], database::first_column).map_err(super::sql)?;
        if empty {
            if files[1].is_some() || files[3].is_some() {
                let reason = "空库仍有 SQLite 日志，无法安全核对原任务";
                snapshot.rebuild = Some(Origin::Blocked(reason.into()));
                report(snapshot, reason.into(), Some(self.root));
                return Ok(());
            }
            missing(snapshot, self.root, self.data)?;
            return personal::capture_legacy(self.root, None, snapshot);
        }
        // 结构核验失败时仅展示可验证的独立记录，不建立 schema 可信头。
        let source_version = match version(&db) {
            Ok(version) => version,
            Err(error) => return self.incompatible(&db, error, snapshot),
        };
        identified(self.config, self.root)?;
        if source_version == database::current_version() {
            return self.current(&db, snapshot, main);
        }
        migrated_view(&db, |reading| project((self.data, self.root), reading, snapshot))
    }

    fn current(&self, db: &Connection, snapshot: &mut Snapshot, main: MainFile) -> io::Result<()> {
        let commit = read_commit(db)?;
        project((self.data, self.root), db, snapshot)?;
        crate::server::metadata::game_files::capture(self.data, db, snapshot);
        // 结构完整但业务表不曾写入时，和未丢失数据的普通库区分开。
        if reset(db)? {
            let guard = super::source::settled(db).and_then(|()| disk_settled(self.data, Some(db)));
            snapshot.rebuild = Some(guard.err().map_or(Origin::Reset, |e| Origin::Blocked(e.to_string())));
            snapshot.witnesses.insert((KIND.into(), KEY.into()), reset_witness(self.root)?);
        }
        verify_merge(self.config, self.root, main)?;
        snapshot.database_file = Some(main.identity());
        snapshot.database_birth = main.birth;
        snapshot.database_commit = commit;
        Ok(())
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
            report(snapshot, "已识别重构前的数据库；请预览并确认重建新库".into(), Some(self.root));
            return Ok(());
        }
        personal::capture_readable(db, snapshot);
        // 只查询冻结定义仍然匹配的表，某一业务域读错不遮挡其他稳定键。
        if let Ok(version) = database::verify_history(db) {
            capture_readable((self.data, db), snapshot, version);
        }
        let authorized = super::source::settled(db).and_then(|()| disk_settled(self.data, Some(db)));
        snapshot.rebuild = Some(authorized.err().map_or(Origin::Readable, |e| Origin::Blocked(e.to_string())));
        Err(error)
    }

    fn legacy_rows(&self, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let stage = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir()?;
        let private = directory(stage.path())?;
        database::stage_pre_refactor_in(db, &private, DATABASE_FILE.as_ref()).map_err(io::Error::other)?;
        let copy = readonly(&private, DATABASE_FILE.as_ref())?;
        disk_settled(self.data, Some(&copy))?;
        project_rows((self.data, self.root), &copy, snapshot)
    }
}

fn reset(db: &Connection) -> io::Result<bool> {
    // 非业务默认项不算原记录；终态历史仍用来辨认这不是一份全新的空库。
    const EMPTY: &str = "SELECT NOT (
        EXISTS(SELECT 1 FROM game_installations) OR EXISTS(SELECT 1 FROM managed_installations)
        OR EXISTS(SELECT 1 FROM game_directory_imports) OR EXISTS(SELECT 1 FROM game_launch_profiles)
        OR EXISTS(SELECT 1 FROM proton_imports) OR EXISTS(SELECT 1 FROM migoto_importer_options)
        OR EXISTS(SELECT 1 FROM migoto_global WHERE enabled<>0)
        OR EXISTS(SELECT 1 FROM install_history) OR EXISTS(SELECT 1 FROM game_maintenance_runs)
    )";
    db.query_row(EMPTY, [], database::first_column).map_err(super::sql)
}

type Readable = fn(&Path, &Connection, &mut Snapshot) -> io::Result<()>;

fn capture_readable((data, db): (&Path, &Connection), snapshot: &mut Snapshot, version: usize) {
    // 游戏证据还依赖已结算证明及元数据表；不执行无法核验定义的表或视图。
    const GAME: &[&str] =
        &["game_installations", "game_installed_metadata", "game_installation_proofs", "game_removals", "install_history"];
    // 各领域独立枚举，即使某个表损坏，也不遮挡其他表的可保全证据。
    let domains: [(&str, &[&str], Readable); 3] = [
        (component::KIND, &["managed_installations"], component::capture),
        (game::KIND, GAME, game::capture),
        (directory_imports::KIND, &[directory_imports::KIND], directory_imports::capture),
    ];
    for (kind, tables, capture) in domains {
        if tables.iter().all(|table| matches!(database::known_table(db, version, table), Ok(true))) && capture(data, db, snapshot).is_err()
        {
            snapshot.issues.push((kind.into(), "*".into(), "无法完整读取原登记，未核验的行仍留在原库".into()));
        }
    }
}

pub(super) fn before_publication(
    (data, config): (&Path, &Path),
    root: &File,
    writer: Option<(&Connection, MainFile)>,
) -> io::Result<Snapshot> {
    let mut snapshot = Snapshot::default();
    // 当前库从写事务回读；坏库和空库则复用报告对见证和缺失的判定。
    match writer {
        Some((db, main)) => Capture { data, config, root }.current(db, &mut snapshot, main)?,
        None => capture((data, config), root, &mut snapshot)?,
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

fn project_rows((data, config): (&Path, &File), db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    personal::capture_db(config, db, snapshot)?;
    installs::capture_db(data, db, snapshot)?;
    directory_imports::capture(data, db, snapshot)
}

pub(in crate::server::metadata) fn candidate((data, config): (&Path, &File), parent: &File, name: &OsStr) -> io::Result<Snapshot> {
    let db = readonly(parent, name)?;
    if version(&db)? != database::current_version() {
        return Err(super::invalid("暂存数据库不是当前结构"));
    }
    disk_settled(data, Some(&db))?;
    let mut snapshot = Snapshot::default();
    project((data, config), &db, &mut snapshot)?;
    // 各项的现场错误只阻断对应关系；发布器在此快照上逐一回读所选键。
    Ok(snapshot)
}

fn project(roots: (&Path, &File), db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    // 只有各业务投影均完成，才发布代表当前结构通过核验的 schema 项。
    project_rows(roots, db, snapshot)?;
    snapshot.items.push(Item { kind: KIND.into(), key: KEY.into(), value: schema_value() });
    Ok(())
}

fn report_orphan(files: &Group, root: &File, snapshot: &mut Snapshot) {
    // 只有 SQLite 日志不能建立可信库，仍可独立读取旧版文件配置。
    if let Some(index) = files[1..].iter().position(Option::is_some) {
        let reason = format!("发现 SQLite 日志 {}，缺少可核验的主库，请离线核对", FILES[index + 1]);
        snapshot.rebuild = Some(Origin::Blocked(reason.clone()));
        report(snapshot, reason, Some(root));
    }
}
