//! 隔离的 SQLite 和真实目录覆盖可轮替范围、容量门限及进程中断。

use super::*;
use crate::server::database::{
    migration::backup::{BackupPlan, Origin, before_upgrade, write_candidate},
    pinned::Directory,
};
use rusqlite::{OpenFlags, TransactionBehavior};
use std::{
    env, fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::{self, Command},
};

const SQL: &str = "SELECT value FROM contents";
// 子进程使用不同的业务值区分发布前后的副本，退出码只负责确认中断时点。
const BREAKPOINT: &str = "SSMT4_TEST_BACKUP_RETENTION_BREAKPOINT";
const INTERRUPTED: i32 = 73;

fn fixture() -> DatabaseResult<(tempfile::TempDir, PathBuf)> {
    let home = tempfile::tempdir()?;
    let root = home.path().join(".SSMT4-Linux/config");
    fs::create_dir_all(&root)?;
    // 每个用例有私有配置根；备份凭证要绑定其真实目录和文件身份。
    let live = Connection::open(root.join(DATABASE_FILE))?;
    live.execute_batch("CREATE TABLE contents(value TEXT NOT NULL); INSERT INTO contents VALUES ('seed');")?;
    Ok((home, root))
}

fn update(root: &Path, row: &str) -> DatabaseResult<Connection> {
    let source = Connection::open(root.join(DATABASE_FILE))?;
    let updated = source.execute("UPDATE contents SET value=?1", [row])?;
    assert_eq!(updated, 1);
    Ok(source)
}

fn automatic(root: &Path, row: &str) -> DatabaseResult<PathBuf> {
    let mut source = update(root, row)?;
    let anchor = Directory::pin(&File::open(root)?)?;
    // 用真正的即时写事务固定原库代次，再走生产升级的备份入口。
    let expected = source.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved = before_upgrade(&anchor, DATABASE_FILE.as_ref(), &expected)?;
    let committed = expected.commit();
    committed?;
    Ok(root.join(saved))
}

fn value(path: &Path) -> DatabaseResult<String> {
    // 只读打开避免见证检查本身修改数据库或意外补建已删除的点。
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let found = db.query_row(SQL, [], |row| row.get(0));
    found.map_err(Into::into)
}

fn manual(root: &Path) -> DatabaseResult<PathBuf> {
    let source = update(root, "manual")?;
    // 手动恢复点与自动备份共用写入器，但不应该获得轮替凭证。
    let path = BackupPlan::new(&source, &File::open(root)?, Origin::Protected).save_verified(|dir| write_candidate(&source, dir))?;
    Ok(root.join(path))
}

#[test]
fn count_rotation_leaves_legacy_manual_and_copied_credentials_alone() -> DatabaseResult<()> {
    let (_home, root) = fixture()?;
    let manual = manual(&root)?;
    // 保留正式名称与相同凭证字节，只替换凭证的 inode。
    let imported = root.join(complete(&File::open(&root)?, &update(&root, "imported")?)?);
    let receipt = imported.with_file_name(RECEIPT);
    let hand_copy = imported.with_file_name("manual-receipt");
    let imported_proof = fs::read(&receipt)?;
    write_evidence(&hand_copy, &imported_proof)?;
    let replaced = fs::rename(hand_copy, &receipt);
    replaced?;
    let first = automatic(&root, "first")?;
    let second = automatic(&root, "second")?;
    let copy = root.join(format!("{}{}", &STAGING_PREFIX[1..], "ManualCopy123456"));
    fs::create_dir(&copy)?;
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700))?;
    // 连同凭证一起另存，也不能把用户副本变成受管点。
    let proof = fs::read(first.with_file_name(RECEIPT))?;
    write_evidence(&copy.join(RECEIPT), &proof)?;
    fs::copy(&first, copy.join(DATABASE_FILE))?;
    let original_copy = fs::read(copy.join(DATABASE_FILE))?;
    assert_eq!(value(&first)?, "first");
    assert_eq!(value(&second)?, "second");

    let newest = automatic(&root, "newest")?;
    // 文件时间可能并列；只允许删掉两份旧受管点中的一份，并验证剩下的内容。
    let survivors = [(first, "first"), (second, "second")].into_iter().filter(|(path, _)| path.exists()).collect::<Vec<_>>();
    assert_eq!(survivors.len(), 1);
    assert_eq!(value(&survivors[0].0)?, survivors[0].1);
    assert_eq!(value(&newest)?, "newest");
    assert_eq!(value(&manual)?, "manual");
    let copied_db = fs::read(copy.join(DATABASE_FILE))?;
    let copied_receipt = fs::read(copy.join(RECEIPT))?;
    assert_eq!(copied_db, original_copy);
    assert_eq!(copied_receipt, proof);
    assert_eq!(value(&imported)?, "imported");
    let replaced_receipt = fs::read(&receipt)?;
    assert_eq!(replaced_receipt, imported_proof);
    Ok(())
}

fn write_evidence(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("写入夹具 {}：{error}", path.display())))
}

fn complete(root: &File, source: &Connection) -> DatabaseResult<PathBuf> {
    // 只发布备份，不提前调用轮替；容量用例会自行选择门槛。
    BackupPlan::new(source, root, Origin::Automatic).save_private(|dir| write_candidate(source, dir))
}

fn slot(path: &Path) -> &OsStr {
    path.parent().unwrap().file_name().unwrap()
}

fn allocated(path: &Path) -> io::Result<u64> {
    // 测占用块数，不依赖 SQLite 页大小或文件系统是否分配稀疏块。
    let metadata = File::open(path)?.metadata()?;
    Ok(metadata.blocks() * 512)
}

#[test]
fn capacity_equality_corrupt_new_point_and_oversize_last_valid_point() -> DatabaseResult<()> {
    let (_home, root) = fixture()?;
    let parent = File::open(&root)?;
    let manual = manual(&root)?;
    let first = automatic(&root, "first")?;
    let source = update(&root, "damaged")?;
    let damaged = root.join(complete(&parent, &source)?);
    let exact = allocated(&first)? + allocated(&damaged)?;
    // 临界容量只数可证明归属的自动数据库，手动副本即使占空间也不计入。
    rotate(&parent, (slot(&damaged), &source), exact)?;
    assert_eq!(value(&first)?, "first");
    assert_eq!(value(&damaged)?, "damaged");

    let damaged_bytes = b"SQLite backup interrupted after publication";
    write_evidence(&damaged, damaged_bytes)?;
    // 损坏的新点不能担保轮替；比对旧库和损坏的字节，确保两者都未被替换。
    assert!(rotate(&parent, (slot(&damaged), &source), 0).is_err());
    assert_eq!(value(&first)?, "first");
    let rejected_bytes = fs::read(&damaged)?;
    assert_eq!(rejected_bytes, damaged_bytes);
    let source = update(&root, "verified")?;
    let verified = root.join(complete(&parent, &source)?);
    // 即使单个新点超出配额也不能删掉它；未认领的损坏点仍保持原状。
    let limit = allocated(&verified)? - 1;
    rotate(&parent, (slot(&verified), &source), limit)?;
    assert!(!first.parent().unwrap().exists());
    assert_eq!(value(&verified)?, "verified");
    assert_eq!(value(&manual)?, "manual");
    let remaining_bytes = fs::read(&damaged)?;
    assert_eq!(remaining_bytes, damaged_bytes);
    Ok(())
}

#[test]
fn process_interruption_before_and_after_publication_keeps_the_valid_point() -> DatabaseResult<()> {
    if let Ok(phase) = env::var(BREAKPOINT) {
        return interrupt_in_child(&phase);
    }

    let (home, root) = fixture()?;
    let prior = automatic(&root, "prior")?;
    let module = module_path!().split_once("::").unwrap().1;
    // 在同一可执行程序中触发真实退出，不把当前测试线程的环境改成子进程模式。
    for phase in ["before", "after"] {
        let child = Command::new(env::current_exe()?)
            .arg("--exact")
            .arg(format!("{module}::process_interruption_before_and_after_publication_keeps_the_valid_point"))
            .env("HOME", home.path())
            .env(BREAKPOINT, phase)
            .output()?;
        assert_eq!(child.status.code(), Some(INTERRUPTED), "{child:?}");
        assert_eq!(value(&prior)?, "prior");
    }
    // 暂存中的副本已写入但不可轮替；发布之后退出的副本则应被认领。
    let parent = File::open(&root)?;
    let staged = fs::read_dir(&root)?
        .filter_map(Result::ok)
        .find(|entry| entry.file_name().as_encoded_bytes().starts_with(STAGING_PREFIX.as_bytes()))
        .expect("中断留下暂存点")
        .path()
        .join(DATABASE_FILE);
    assert_eq!(value(&staged)?, "before");
    let points = older_points(&parent, "")?;
    let other = points.iter().find(|point| point.name.as_str() != slot(&prior)).unwrap();
    assert_eq!(value(&root.join(&other.name).join(DATABASE_FILE))?, "after");

    // 再升级一次会轮替正常旧点，但不会认领中断留下的隐藏目录。
    let retry = automatic(&root, "retry")?;
    assert_eq!(value(&retry)?, "retry");
    assert_eq!(value(&staged)?, "before");
    assert_eq!(older_points(&parent, "")?.len(), 2);
    Ok(())
}

fn interrupt_in_child(phase: &str) -> DatabaseResult<()> {
    let root = PathBuf::from(env::var_os("HOME").unwrap()).join(".SSMT4-Linux/config");
    let parent = File::open(&root)?;
    let source = update(&root, phase)?;
    BackupPlan::new(&source, &parent, Origin::Automatic).save_private(|dir| {
        write_candidate(&source, dir)?;
        if phase == "before" {
            // 退出不运行 TempDir 的析构，留下确实写入并同步但未核验的暂存文件。
            process::exit(INTERRUPTED);
        }
        Ok(())
    })?;
    process::exit(INTERRUPTED);
}
