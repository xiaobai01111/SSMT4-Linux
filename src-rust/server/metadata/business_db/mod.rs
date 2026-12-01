//! 健康库以业务事务原位合并；坏库在配置卷暂存，并凭清单发布。

mod capture;
mod publication;
mod source;

pub(super) use capture::{candidate, capture};
pub(super) use publication::resume_with;

use super::{Item, Snapshot, directory_imports, installs, invalid, personal, sql};
use crate::server::{
    config::DATABASE_FILE,
    database::{self, Database},
    filesystem::locations::backup_sqlite_snapshot,
};
use publication::{Group, Mark, NAME_BYTES, ORIGINAL, PREFIX, REPLACEMENT, group, mark, publish_with, write_journal};
use rusqlite::Connection;
use rustix::fs::{Mode, OFlags, open};
use serde_json::{Value, json};
use source::{Source, readonly, version, writer};
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs::{self, File, OpenOptions, Permissions},
    io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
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

enum Publish {
    Merge { db: Connection, main: Mark },
    Replace,
}

// 持有暂存目录至发布；若未交给持久计划，则丢弃阶段会清理未发布内容。
pub(super) struct Staged {
    config: PathBuf,
    root: File,
    work: TempDir,
    mode: Publish,
}

fn prepare_merge((config, path): (&Path, &Path), (root, source): (&File, &Source)) -> io::Result<Option<(Connection, Mark)>> {
    let Source::Current(main) = *source else {
        return Ok(None);
    };
    let db = writer(path)?;
    // 只固定文件身份；同一文件的新提交由锁内的计划前态或允许的续作后态判断。
    verify_merge(config, root, main)?;
    if version(&db)? != database::current_version() {
        return Err(invalid("预检期间数据库版本改变"));
    }
    Ok(Some((db, main)))
}

fn snapshot_original(path: &Path, work: &Path) -> io::Result<()> {
    // 保持原连接的业务写锁，用第二个读事务保全未修改的提交快照。
    let original = work.join(ORIGINAL);
    let archive = original.join(DATABASE_FILE);
    let snapshot = readonly(path)?;
    // 显式读取建立快照，避免 Backup 过程中才首次决定应看到的事务代次。
    let _: i32 = snapshot.query_row("PRAGMA user_version", [], database::first_column).map_err(sql)?;
    backup_sqlite_snapshot(&snapshot, &archive).map_err(sql)?;
    drop(snapshot);
    private_file(&archive)?;
    directory(&original)?.sync_all()?;
    directory(work)?.sync_all()
}

fn prepare_replacement(path: &Path, selection: &Selection<'_>, source: Source) -> io::Result<()> {
    let damaged = source.replacement_base(path)?;
    let mut db = Database::open_at(path).map_err(io::Error::other)?;
    // 先携带未选的可读数据，再覆盖明确选中的项，整个替换库仍未发布。
    db.write_transaction(|tx| {
        if let Some(reader) = &damaged {
            personal::keep_readable(reader, tx).map_err(database::DatabaseError::from)?;
        }
        selection.apply(tx).map_err(database::DatabaseError::from)
    })
    .map_err(io::Error::other)?;
    // 替换库发布的是一个主库文件，不能依赖留在暂存目录的 WAL。
    db.read_connection().map_err(io::Error::other)?.pragma_update(None, "journal_mode", "DELETE").map_err(sql)?;
    db.shutdown().map_err(io::Error::other)?;
    version(&readonly(path)?)?;
    private_file(path)
}

fn work_directory(config: &Path) -> io::Result<TempDir> {
    // 暂存必须在目标配置卷，发布和保全不跨文件系统。
    let work =
        tempfile::Builder::new().prefix(PREFIX).rand_bytes(NAME_BYTES).permissions(Permissions::from_mode(0o700)).tempdir_in(config)?;
    let archive = fs::DirBuilder::new().mode(0o700).create(work.path().join(ORIGINAL));
    archive?;
    // 同一暂存目录同时保存替换候选和隔离原件，续作不依赖其他目录。
    Ok(work)
}

pub(super) fn stage<'a>(
    (data, config): (&Path, &Path),
    rebuild: bool,
    checked: impl FnOnce(Snapshot) -> io::Result<Vec<&'a Item>>,
) -> io::Result<Option<(Staged, Vec<&'a Item>)>> {
    let root = directory(config)?;
    let before = group(&root)?;
    let path = config.join(DATABASE_FILE);
    let source = Source::inspect(&path, before[0], rebuild)?;
    let merge = prepare_merge((config, &path), (&root, &source))?;
    let snapshot = capture::before_publication((data, config), merge.as_ref().map(|(db, _)| db))?;
    let items = checked(snapshot)?;
    if items.is_empty() {
        return Ok(None);
    }
    let selection = Selection::new(data, &items)?;
    let work = work_directory(config)?;
    let mode = if let Some((db, main)) = merge {
        // 健康库的事务保持打开，快照完成后才写入选中的行。
        snapshot_original(&path, work.path())?;
        selection.apply(&db)?;
        Publish::Merge { db, main }
    } else {
        // 坏库暂存期间不动现场，清单持久化后才允许计划记录替换标识。
        prepare_replacement(&work.path().join(REPLACEMENT), &selection, source)?;
        write_journal(work.path(), &root, before)?;
        Publish::Replace
    };
    Ok(Some((Staged { config: config.into(), root, work, mode }, items)))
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

    pub(super) fn publish(self, before: impl FnOnce(&Path) -> io::Result<()>) -> io::Result<()> {
        let Self { config, root, work, mode } = self;
        match mode {
            Publish::Merge { db, main } => {
                verify_merge(&config, &root, main)?;
                // 一次 SQLite 提交负责全部所选行；原件保全不能随事务撤销。
                drop(work.keep());
                root.sync_all()?;
                let committed = db.execute_batch("COMMIT");
                committed.map_err(sql)
            }
            Publish::Replace => {
                let work = work.keep();
                identified(&config, &root)?;
                publish_with(&root, &directory(&work)?, before)
            }
        }
    }
}

fn verify_merge(config: &Path, root: &File, main: Mark) -> io::Result<()> {
    // 写事务守住库内容，仍需检查目录项没有被外部工具移开或替换。
    identified(config, root)?;
    let found = mark(root, DATABASE_FILE)?.ok_or_else(|| invalid("业务库已消失"))?;
    if !main.same_file(found) {
        return Err(invalid("业务库身份已改变"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use publication::FILES;

    #[test]
    fn replacement_resumes_after_one_sidecar_was_preserved() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let config = temp.path();
        // WAL、SHM 与回滚日志作为一组原件；这里特意不提供主库。
        for name in &FILES[1..] {
            let sidecar = fs::write(config.join(name), name.as_bytes());
            sidecar?;
        }
        let item = Item { kind: KIND.into(), key: KEY.into(), value: schema_value() };
        let (mut staged, _) = stage((config, config), false, |_| Ok(vec![&item]))?.expect("选择应生成替换暂存");
        let id = staged.id().expect("替换需要日志标识").to_owned();
        drop(staged);
        let archive = config.join(&id).join(ORIGINAL);
        // 模拟第一条日志已持久移动、主库尚未发布时被中断。
        let moved = fs::rename(config.join(FILES[1]), archive.join(FILES[1]));
        moved?;
        resume_with(config, &id, |_| Ok(()))?;
        // 再执行一次，不应重新保全已移动的任何一个成员。
        resume_with(config, &id, |_| Ok(()))?;
        // 保存下来的日志字节应和现场一致，且不能留在新主库旁。
        for name in &FILES[1..] {
            let saved = fs::read(archive.join(name))?;
            assert_eq!(saved, name.as_bytes());
            assert!(!config.join(name).exists());
        }
        assert_eq!(version(&readonly(&config.join(DATABASE_FILE))?)?, database::current_version());
        Ok(())
    }
}
