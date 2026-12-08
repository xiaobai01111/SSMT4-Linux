//! 健康库以业务事务原位合并；坏库在配置卷暂存，并凭清单发布。

mod capture;
mod publication;
mod source;

pub(super) use capture::{candidate, capture};
pub(super) use publication::resume_with;

use super::{Item, Snapshot, database_io, directory_imports, installs, invalid, personal, plan::ReadOnly, sql};
use crate::server::{
    config::DATABASE_FILE,
    database::{self, Database, PinnedConnection},
    filesystem::descriptor,
};
use publication::{Group, MainFile, Mark, NAME_BYTES, ORIGINAL, PREFIX, REPLACEMENT, group, publish_with, write_journal};
use rusqlite::Connection;
use rustix::fs::{Mode, OFlags, mkdirat, open};
use serde_json::{Value, json};
use source::{Source, readonly, version, writer};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{File, OpenOptions, Permissions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};
use tempfile::TempDir;

pub(super) const KIND: &str = "database";
pub(super) const KEY: &str = "schema";

pub(super) fn is_kind(kind: &str) -> bool {
    kind == KIND || kind == directory_imports::KIND || personal::is_kind(kind) || installs::is_kind(kind)
}

pub(super) fn schema_value() -> Value {
    // 已验证的旧版与当前版具有相同逻辑身份，自动升级本身不是外部编辑。
    json!({"formatVersion": 1, "schema": "embedded"})
}

fn directory(path: &Path) -> io::Result<File> {
    // 目录句柄给后续身份校验及同步使用；不能跟随配置根末级符号链接。
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let fd = open(path, flags, Mode::empty())?;
    Ok(File::from(fd))
}

fn identity(dir: &File) -> io::Result<(u64, u64)> {
    let meta = dir.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn identified(path: &Path, dir: &File) -> io::Result<()> {
    // 路径名可在预检期间被换掉，实际发布前仍必须指向持有的目录。
    if identity(&directory(path)?)? != identity(dir)? {
        return Err(invalid("业务库所在目录身份已改变"));
    }
    Ok(())
}

fn private_file(path: &Path) -> io::Result<()> {
    // 替换候选和保留的完整快照都可能含现场凭据，同步前收紧权限。
    let file = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(invalid("SQLite 暂存不是普通文件"));
    }
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.sync_all()
}

// 选择仅借用已复查的项目，保全目录不会持有或扩大调用者的选择。
struct Selection<'a> {
    data: &'a Path,
    items: &'a [&'a Item],
}

impl<'a> Selection<'a> {
    fn new(data: &'a Path, items: &'a [&'a Item]) -> io::Result<Self> {
        // 一个 SQLite 事务只接受选中的稳定键，不能以重复项确定覆盖顺序。
        let mut keys = BTreeSet::new();
        if items.iter().any(|item| !is_kind(&item.kind) || !keys.insert((&item.kind, &item.key))) {
            return Err(invalid("数据库还原项目重复或类型无效"));
        }
        Ok(Self { data, items })
    }

    fn apply(&self, db: &Connection) -> io::Result<()> {
        for item in self.items {
            apply_row(self.data, db, item)?;
        }
        // 回读核对整个事务的结构及完整性；失败在提交前中止。
        if version(db)? != database::current_version() {
            return Err(invalid("目标数据库不是当前发布结构"));
        }
        Ok(())
    }
}

fn apply_row(data: &Path, db: &Connection, item: &Item) -> io::Result<()> {
    match item.kind.as_str() {
        KIND if item.key == KEY && item.value == schema_value() => Ok(()),
        kind if personal::is_kind(kind) => personal::restore_db(db, item),
        kind if installs::is_kind(kind) => installs::restore_db(data, db, item),
        directory_imports::KIND => directory_imports::restore(data, db, item),
        _ => Err(invalid("不允许重放此类数据库记录")),
    }
}

fn read_commit(db: &Connection) -> io::Result<Option<String>> {
    // 未执行过原位恢复的数据库没有记录；读取失败不能作为无凭据继续。
    let mut stmt = db.prepare("SELECT singleton, token FROM main.metadata_recovery_commit LIMIT 2").map_err(sql)?;
    let mut rows = stmt.query([]).map_err(sql)?;
    let Some(row) = rows.next().map_err(sql)? else { return Ok(None) };
    let id: i64 = row.get(0).map_err(sql)?;
    // 只校验凭据格式，不把损坏行中的字符串拼入诊断。
    let bytes = row.get_ref(1).map_err(sql)?.as_str().map_err(|_| invalid("业务库恢复提交凭据不是文本"))?;
    if id != 1 || bytes.len() != 32 || !bytes.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) {
        return Err(invalid("业务库恢复提交凭据无效"));
    }
    let token = bytes.to_owned();
    if rows.next().map_err(sql)?.is_some() {
        return Err(invalid("业务库有多条恢复提交凭据"));
    }
    Ok(Some(token))
}

fn record_commit(db: &Connection, commit: &str) -> io::Result<()> {
    let statement = "INSERT INTO main.metadata_recovery_commit(singleton,token) VALUES(1,?1)
         ON CONFLICT(singleton) DO UPDATE SET token=excluded.token RETURNING token=?1";
    let matched: bool = db.query_row(statement, [commit], database::first_column).map_err(sql)?;
    matched.then_some(()).ok_or_else(|| invalid("业务库恢复提交凭据回读不匹配"))
}

// 两种发布方式共用保全位置，只有原位事务持有主库身份与写锁。
enum Publish {
    Merge { db: PinnedConnection, main: MainFile },
    Replace,
}

// 持有暂存目录至发布；若未交给持久计划，则丢弃阶段会清理未发布内容。
pub(super) struct Staged {
    config: PathBuf,
    work: TempDir,
    staged: File,
    root: File,
    mode: Publish,
}

fn prepare_merge(config: &Path, root: &File, source: &Source) -> io::Result<Option<(PinnedConnection, MainFile)>> {
    let Source::Current(mark) = *source else {
        return Ok(None);
    };
    let main = MainFile::inspect(root, mark)?;
    let db = writer(root)?;
    // 只固定文件身份；同一文件的新提交由锁内的计划前态或允许的续作后态判断。
    verify_merge(config, root, main)?;
    if version(&db)? != database::current_version() {
        return Err(invalid("预检期间数据库版本改变"));
    }
    Ok(Some((db, main)))
}

fn snapshot_original(root: &File, work: &File) -> io::Result<()> {
    // 保持原连接的业务写锁，用第二个读事务保全未修改的提交快照。
    let original = directory(&descriptor(work).join(ORIGINAL))?;
    let snapshot = readonly(root, DATABASE_FILE.as_ref())?;
    // 显式读取建立快照，避免 Backup 过程中才首次决定应看到的事务代次。
    let _: i32 = snapshot.query_row("PRAGMA user_version", [], database::first_column).map_err(sql)?;
    database::backup_snapshot_in(&snapshot, &original, DATABASE_FILE.as_ref()).map_err(database_io)?;
    drop(snapshot);
    private_file(&descriptor(&original).join(DATABASE_FILE))?;
    original.sync_all()?;
    work.sync_all()
}

fn prepare_replacement(work: &File, selection: &Selection<'_>, (source, snapshot): (Source, &Snapshot)) -> io::Result<()> {
    let name = OsStr::new(REPLACEMENT);
    let damaged = source.replacement_base(work, name)?;
    let mut db = Database::open_named_in(work, name).map_err(database_io)?;
    // 先携带未选的可读数据，再覆盖明确选中的项，整个替换库仍未发布。
    db.write_transaction(|tx| {
        if let Some(reader) = &damaged {
            personal::keep_readable(reader, tx).map_err(database::DatabaseError::from)?;
            source::carry_registrations((reader, tx), selection.data, &snapshot.items).map_err(database::DatabaseError::from)?;
        }
        // 整库副本也不能继承原件的原位提交凭据。
        tx.execute_batch("DELETE FROM main.metadata_recovery_commit")?;
        selection.apply(tx).map_err(database::DatabaseError::from)
    })
    .map_err(database_io)?;
    // 替换库发布的是一个主库文件，不能依赖留在暂存目录的 WAL。
    db.read_connection().map_err(database_io)?.pragma_update(None, "journal_mode", "DELETE").map_err(sql)?;
    db.shutdown().map_err(database_io)?;
    // 关闭写句柄后通过只读路径核验将要发布的单文件。
    let staged = readonly(work, name)?;
    version(&staged)?;
    private_file(&descriptor(work).join(name))
}

fn work_directory(config: &File) -> io::Result<(TempDir, File)> {
    // 暂存必须在目标配置卷，发布和保全不跨文件系统。
    let work = tempfile::Builder::new()
        .prefix(PREFIX)
        .rand_bytes(NAME_BYTES)
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(descriptor(config))?;
    let staged = directory(work.path())?;
    mkdirat(&staged, ORIGINAL, Mode::RWXU)?;
    Ok((work, staged))
}

pub(super) fn stage<'a>(
    (data, config, root): (&Path, &Path, &File),
    (rebuild, commit): (bool, Option<&str>),
    checked: impl FnOnce(Snapshot) -> io::Result<(Vec<&'a Item>, Snapshot)>,
) -> io::Result<Option<(Staged, Vec<&'a Item>)>> {
    let root = root.try_clone()?;
    // 保存原件组的前态，后续清单必须证明仍是同一个文件组。
    let before = group(&root)?;
    let source = Source::inspect(&root, before[0], rebuild)?;
    ReadOnly::Config.check(&root)?;
    let merge = prepare_merge(config, &root, &source)?;
    // 已绑定原位提交凭据的计划不能续作成整库替换。
    if commit.is_some() && merge.is_none() {
        return Err(super::plan::stale());
    }
    let snapshot = capture::before_publication((data, config), &root, merge.as_ref().map(|(db, main)| (&**db, *main)))?;
    // 原位写事务和坏库探测都在记录待办前回读，再由上层核对选择。
    let (items, snapshot) = checked(snapshot)?;
    if items.is_empty() {
        return Ok(None);
    }
    let selection = Selection::new(data, &items)?;
    let classify = |error| ReadOnly::Config.classify(error);
    let (work, staged) = work_directory(&root).map_err(classify)?;
    let mode = if let Some((db, main)) = merge {
        // 健康库的事务保持打开，快照完成后才写入选中的行。
        snapshot_original(&root, &staged).map_err(classify)?;
        selection.apply(&db)?;
        if let Some(commit) = commit {
            // 所有选中行回读后再记录；SQLite 同一次提交使两者一起可见。
            record_commit(&db, commit)?;
        }
        Publish::Merge { db, main }
    } else {
        // 坏库暂存期间不动现场，清单持久化后才允许计划记录替换标识。
        prepare_replacement(&staged, &selection, (source, &snapshot)).map_err(classify)?;
        write_journal(&staged, &root, before).map_err(classify)?;
        Publish::Replace
    };
    Ok(Some((Staged { config: config.into(), root, work, staged, mode }, items)))
}

impl Staged {
    pub(super) fn id(&mut self) -> Option<&str> {
        if !matches!(self.mode, Publish::Replace) {
            return None;
        }
        // 一旦计划取得标识，失败不能删除清单或待发布副本。
        self.work.disable_cleanup(true);
        self.work.path().file_name().and_then(OsStr::to_str)
    }

    // 替换时回调先核对库所引用的外部证据；原位提交不走该分支。
    pub(super) fn publish(self, before: impl FnOnce(&File, &OsStr) -> io::Result<()>) -> io::Result<Option<(u64, u64)>> {
        let Self { config, root, work, staged, mode } = self;
        match mode {
            Publish::Merge { db, main } => {
                verify_merge(&config, &root, main)?;
                ReadOnly::Config.check(&root)?;
                // 一次 SQLite 提交负责全部所选行；原件保全不能随事务撤销。
                drop(work.keep());
                root.sync_all()?;
                let committed = db.execute_batch("COMMIT");
                committed.map(|()| None).map_err(sql)
            }
            Publish::Replace => {
                drop(work.keep());
                identified(&config, &root)?;
                publish_with(&root, &staged, before).map(Some)
            }
        }
    }
}

fn verify_merge(config: &Path, root: &File, main: MainFile) -> io::Result<()> {
    // 写事务守住库内容，仍需检查目录项没有被外部工具移开或替换。
    identified(config, root)?;
    main.verify(root)
}

/// 仅以当前结构的原业务库取证；回调完成前保留同一个只读事务。
pub(super) fn with_game_archive<T>(
    (data, config, root): (&Path, &Path, &File),
    target: (&str, i64),
    publish: impl FnOnce(Snapshot) -> io::Result<T>,
) -> io::Result<T> {
    let files = group(root)?;
    let main = MainFile::inspect(root, files[0].ok_or(io::ErrorKind::NotFound)?)?;
    let db = readonly(root, DATABASE_FILE.as_ref())?;
    if version(&db)? != database::current_version() {
        return Err(invalid("无法从非当前版业务库维修游戏恢复副本"));
    }
    let mut snapshot = Snapshot { database_file: Some(main.identity()), database_birth: main.birth, ..Snapshot::default() };
    crate::server::game_install::installed_metadata::recovery::capture_archive((data, &db), target, &mut snapshot)?;
    verify_merge(config, root, main)?;
    let result = publish(snapshot)?;
    verify_merge(config, root, main)?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use publication::FILES;
    use std::fs;

    const FIRST: &str = "0123456789abcdef0123456789abcdef";
    const NEXT: &str = "123456789abcdef0123456789abcdef0";

    #[test]
    fn recovery_commit_and_selected_rows_share_one_transaction() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let config = temp.path();
        let root = directory(config)?;
        Database::open_named_in(&root, DATABASE_FILE.as_ref()).and_then(Database::shutdown).map_err(io::Error::other)?;
        let import = |path: &str| Item { kind: "proton_imports".into(), key: path.into(), value: json!({"formatVersion":1, "path":path}) };
        let first = import("/first");
        let next = import("/next");
        let stage_row = |item: &Item, commit: &str, prior: Option<&str>| {
            let staged = stage((config, config, &root), (false, Some(commit)), |snapshot| {
                assert_eq!(snapshot.database_commit.as_deref(), prior);
                assert!(!snapshot.items.iter().any(|row| row.key == item.key));
                Ok((vec![item], snapshot))
            })?;
            let Some((staged, _)) = staged else { return Err(invalid("恢复必须生成原位暂存")) };
            Ok(staged)
        };
        stage_row(&first, FIRST, None)?.publish(|_, _| unreachable!("不是替换计划"))?;
        // 丢弃已暂存但未提交的第二项；重试仍须读到第一项的凭据和业务值。
        drop(stage_row(&next, NEXT, Some(FIRST))?);
        let staged = stage_row(&next, NEXT, Some(FIRST))?;
        let archive = directory(&descriptor(&staged.staged).join(ORIGINAL))?;
        staged.publish(|_, _| unreachable!("不是替换计划"))?;

        let mut snapshot = Snapshot::default();
        capture((config, config), &root, &mut snapshot)?;
        assert_eq!(snapshot.database_commit.as_deref(), Some(NEXT));
        assert!(snapshot.items.iter().any(|item| item.key == next.key && item.value == next.value));
        assert!(!snapshot.items.iter().any(|item| item.kind == "metadata_recovery_commit"));
        let archived = readonly(&archive, DATABASE_FILE.as_ref())?;
        assert_eq!(read_commit(&archived)?.as_deref(), Some(FIRST));
        let path: String = archived.query_row("SELECT path FROM proton_imports", [], database::first_column).map_err(sql)?;
        assert_eq!(path, first.key);
        Ok(())
    }

    #[test]
    fn corrupt_commit_marker_cannot_prove_recovery() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let config = temp.path();
        let root = directory(config)?;
        let db = Database::open_named_in(&root, DATABASE_FILE.as_ref()).map_err(io::Error::other)?;
        let writer = db.read_connection().map_err(io::Error::other)?;
        // 模拟损坏数据留下可查行，但它不能作为已验证业务库的提交凭据。
        let corruption = "PRAGMA ignore_check_constraints=ON; INSERT INTO metadata_recovery_commit VALUES(1,'invalid-mark')";
        writer.execute_batch(corruption).map_err(sql)?;
        db.shutdown().map_err(io::Error::other)?;
        let mut snapshot = Snapshot::default();
        capture((config, config), &root, &mut snapshot)?;
        assert!(snapshot.database_commit.is_none());
        assert!(snapshot.database_file.is_none());
        assert!(snapshot.issues.iter().any(|(kind, key, _)| kind == KIND && key == KEY));
        assert!(!snapshot.issues.iter().any(|(_, _, reason)| reason.contains("invalid-mark")));
        Ok(())
    }

    #[test]
    fn replacement_resumes_after_one_sidecar_was_preserved() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let config = temp.path();
        let root = directory(config)?;
        // WAL、SHM 与回滚日志作为一组原件；这里特意不提供主库。
        for name in &FILES[1..] {
            let sidecar = fs::write(config.join(name), name.as_bytes());
            sidecar?;
        }
        let item = Item { kind: KIND.into(), key: KEY.into(), value: schema_value() };
        let rejected = stage((config, config, &root), (false, Some(FIRST)), |_| unreachable!("绑定计划不能切换数据库"));
        assert!(rejected.is_err());
        let (mut staged, _) =
            stage((config, config, &root), (false, None), |snapshot| Ok((vec![&item], snapshot)))?.expect("选择应生成替换暂存");
        let id = staged.id().expect("替换需要日志标识").to_owned();
        drop(staged);
        let archive = config.join(&id).join(ORIGINAL);
        // 模拟第一条日志已持久移动、主库尚未发布时被中断。
        let moved = fs::rename(config.join(FILES[1]), archive.join(FILES[1]));
        moved?;
        let first = resume_with(&root, &id, |_, _| Ok(()))?;
        // 再执行一次，不应重新保全已移动的任何一个成员。
        let resumed = resume_with(&root, &id, |_, _| Ok(()))?;
        assert_eq!(resumed, first);
        assert_eq!(publication::mark(&root, DATABASE_FILE)?.map(Mark::identity), Some(resumed));
        // 保存下来的日志字节应和现场一致，且不能留在新主库旁。
        for name in &FILES[1..] {
            let saved = fs::read(archive.join(name))?;
            assert_eq!(saved, name.as_bytes());
            assert!(!config.join(name).exists());
        }
        let reader = readonly(&root, DATABASE_FILE.as_ref())?;
        assert_eq!(version(&reader)?, database::current_version());
        assert!(read_commit(&reader)?.is_none());
        Ok(())
    }
}
