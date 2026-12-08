//! 用真实 WAL、已发布备份和故障注入验证升级不接管坏候选。

use super::{IMPORT, head, published_backups, seed, wal_without_checkpoint};
use crate::server::{
    config::DATABASE_FILE,
    database::{
        first_column,
        migration::{Catalog, Connection, DatabaseResult, apply_catalog, apply_with_backup, backup, catalog},
    },
    filesystem::descriptor,
};
use rusqlite::{OpenFlags, TransactionBehavior};
use std::{
    cell::Cell,
    fs,
    path::{Path, PathBuf},
};

const WAL_IMPORT: &str = "/仅在 WAL 中的工具";
const CHANGED_IMPORT: &str = "/已被替换的工具";

// 用另一个连接观察文件，不把持锁连接中的可读数据误认为持久备份。
fn read_only(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn import_count(db: &Connection) -> rusqlite::Result<i64> {
    db.query_row("SELECT count(*) FROM proton_imports", [], first_column)
}

fn import_path(db: &Connection) -> rusqlite::Result<String> {
    db.query_row(IMPORT, [], first_column)
}

fn verify_v1(catalog: &Catalog, db: &Connection) -> DatabaseResult<()> {
    // 候选篡改只改变业务数据，历史、头版本与完整结构仍应通过发布目录核验。
    assert_eq!(head(db)?, 1);
    assert_eq!(catalog.inspect(db)?.version(), 1);
    catalog.verify(db, 1)
}

fn damage_candidate(catalog: &Catalog, candidate: &Path, replacement: Option<&str>) -> DatabaseResult<()> {
    let Some(replacement) = replacement else {
        // 破坏已同步的候选文件，避免权限测试在 root 下失效。
        let written = fs::write(candidate, b"not a SQLite database");
        return written.map_err(Into::into);
    };
    let changed = Connection::open(candidate)?;
    assert_eq!(import_path(&changed)?, WAL_IMPORT);
    assert_eq!(changed.execute("UPDATE proton_imports SET path=?1", [replacement])?, 1);
    assert_eq!(import_count(&changed)?, 1);
    verify_v1(catalog, &changed)
}

struct Fixture<'a> {
    root: &'a Path,
    path: &'a Path,
    parent: &'a fs::File,
    catalog: &'a Catalog,
}

impl Fixture<'_> {
    fn publish_initial(&self, live: &mut Connection) -> DatabaseResult<PathBuf> {
        // 先发布一份不含后续 WAL 提交的有效备份，失败的升级不能碰它。
        let expected = live.transaction_with_behavior(TransactionBehavior::Immediate)?;
        verify_v1(self.catalog, &expected)?;
        let reader = read_only(self.path)?;
        let saved = backup::BackupPlan::new(&expected, self.parent, backup::Origin::Protected)
            .save_verified(|contents| backup::write_candidate(&reader, contents))?;
        let committed = expected.commit();
        committed?;
        Ok(self.root.join(saved))
    }

    fn insert_into_wal(&self, live: &Connection) -> DatabaseResult<()> {
        wal_without_checkpoint(live)?;
        // 保持原连接打开至故障注入和重试，防止关库时检查点消费证据。
        let rows = live.execute("INSERT INTO proton_imports VALUES(?1)", [WAL_IMPORT])?;
        assert_eq!(rows, 1);
        // 只读主文件的独立副本，确认该提交尚未进入检查点。
        let without_wal = self.root.join("without-wal.sqlite3");
        fs::copy(self.path, &without_wal)?;
        let main_only = Connection::open(without_wal)?;
        assert_eq!(import_count(&main_only)?, 0);
        Ok(())
    }

    fn reject_candidate(&self, live: &mut Connection, (previous, replacement): (&PathBuf, Option<&str>)) -> DatabaseResult<()> {
        let injected = Cell::new(false);
        let faulty_backup = |expected: &Connection| {
            // 复制写者已经提交的 WAL，但只允许篡改暂存目录里的候选文件。
            let reader = read_only(self.path)?;
            backup::BackupPlan::new(expected, self.parent, backup::Origin::Automatic).save_verified(|contents| {
                backup::write_candidate(&reader, contents)?;
                let candidate = descriptor(contents).join(DATABASE_FILE);
                damage_candidate(self.catalog, &candidate, replacement)?;
                // 标记必须在候选被破坏之后写入；仅收到错误不能证明注入已发生。
                injected.set(true);
                Ok(())
            })
        };
        let error = apply_with_backup(live, self.catalog, (Some(&faulty_backup), false)).unwrap_err().to_string();
        let candidate_changed = injected.get();
        assert!(candidate_changed, "{error}");
        assert!(error.contains("迁移前备份") && error.contains("未通过核验"), "{error}");
        // 即使备份比较发现差异，失败信息也不能暴露两边的业务行。
        assert!(!error.contains(WAL_IMPORT) && !error.contains(CHANGED_IMPORT), "{error}");
        // 临时文件可以被清理，正式备份集合不能多出未核验的条目。
        let backups = published_backups(self.root)?;
        assert_eq!(backups.as_slice(), std::slice::from_ref(previous));

        let original = read_only(self.path)?;
        verify_v1(self.catalog, &original)?;
        assert_eq!(import_path(&original)?, WAL_IMPORT);
        // 重新打开较早的备份，而不是用仍持有原库快照的连接比对。
        let earlier = read_only(previous)?;
        verify_v1(self.catalog, &earlier)?;
        assert_eq!(import_count(&earlier)?, 0);
        Ok(())
    }
}

#[test]
fn rejects_unreadable_and_changed_backup_candidates_then_retries() -> DatabaseResult<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let path = root.join(DATABASE_FILE);
    let parent = fs::File::open(root)?;
    let catalog = catalog::active()?;
    let mut live = Connection::open(&path)?;
    seed(&mut live, catalog.reference_route(1), 1)?;
    let fixture = Fixture { root, path: &path, parent: &parent, catalog };
    let previous = fixture.publish_initial(&mut live)?;
    fixture.insert_into_wal(&live)?;

    for replacement in [None, Some(CHANGED_IMPORT)] {
        fixture.reject_candidate(&mut live, (&previous, replacement))?;
    }

    // 重试不使用注入回调，走生产迁移入口重新发布可核验的旧代次。
    apply_catalog(&mut live, catalog, (Some(&path), false))?;
    assert_eq!(head(&live)?, catalog.target);
    assert_eq!(import_path(&live)?, WAL_IMPORT);
    let backups = published_backups(root)?;
    assert_eq!(backups.len(), 2);
    assert!(backups.contains(&previous));
    // 两份备份都保留，但只有新备份应含最近的 WAL 提交。
    let saved = read_only(backups.iter().find(|path| **path != previous).unwrap())?;
    verify_v1(catalog, &saved)?;
    assert_eq!(import_path(&saved)?, WAL_IMPORT);
    Ok(())
}
