//! 不能凭日志或文件单侧的版本恢复，实际 I/O 和外部修改都须留下可诊断的状态。

use super::*;
use rustix::io::Errno;
use std::os::unix::fs::PermissionsExt;

// 普通用户依靠真实目录权限失败；root 仍可写只读目录，改在同一个提交点注入 EACCES。
// 调用方决定何时恢复权限，以便检查“目录仍只读但可撤销”的窗口。
fn deny_staging(dir: &Path, point: &'static str) -> io::Result<fs::Permissions> {
    let permissions = dir.metadata()?.permissions();
    fs::set_permissions(dir, fs::Permissions::from_mode(0o500))?;
    if rustix::process::geteuid().is_root() {
        probe::fail_once(point, Errno::ACCESS);
    }
    Ok(permissions)
}

#[test]
fn permission_failure_preserves_completed_items_and_keeps_the_old_index() -> io::Result<()> {
    let root = initialized()?;
    let mut store = open_at(root.path())?;
    let proton = candidate(PROTON, NEW_VERSION)?;
    journal::publish(&mut store, PROTON, (&proton, NEW_VERSION))?;
    let dxvk = candidate(DXVK, NEW_VERSION)?;
    let dir = root.path().join(ACTIVE).join("Dxvk");
    let permissions = deny_staging(&dir, probe::MANIFEST_STAGED)?;
    let failed = journal::publish(&mut store, DXVK, (&dxvk, NEW_VERSION));
    drop(store);
    // 目录仍只读时也可以撤销，因为两份活动文件都未进入新状态。
    let reopened = open_at(root.path());
    fs::set_permissions(&dir, permissions)?;
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(reopened?.contents(PROTON)?, proton);
    assert_eq!(active_version(root.path(), DXVK)?, Some(INITIAL_VERSION));
    assert_eq!(ledger(root.path())?.version(INDEX)?, Some(INITIAL_VERSION));
    assert_eq!(log_phase(root.path())?, None);
    Ok(())
}

#[test]
fn resumes_when_a_full_filesystem_prevents_the_ledger_rename() -> io::Result<()> {
    let root = initialized()?;
    let mut store = open_at(root.path())?;
    let bytes = candidate(PROTON, NEW_VERSION)?;
    // 账本的同目录临时文件已写完，失败发生在它被改名到活动路径之前。
    probe::fail_once(probe::LEDGER_STAGED, Errno::NOSPC);
    let failed = journal::publish(&mut store, PROTON, (&bytes, NEW_VERSION));
    assert_eq!(failed.unwrap_err().raw_os_error(), Some(libc::ENOSPC));
    let repeated = journal::publish(&mut store, PROTON, (&bytes, NEW_VERSION));
    assert!(repeated.is_err());
    // 账本写失败时，已发布清单保留，旧 Store 不得用旧账本开启第二笔写入。
    assert_eq!(active_version(root.path(), PROTON)?, Some(NEW_VERSION));
    assert_eq!(ledger(root.path())?.version(PROTON)?, Some(INITIAL_VERSION));
    drop(store);
    let reopened = open_at(root.path())?;
    assert_eq!(reopened.contents(PROTON)?, bytes);
    assert_eq!(reopened.ledger.version(INDEX)?, Some(INITIAL_VERSION));
    assert_eq!(log_phase(root.path())?, None);
    Ok(())
}

fn edit_record(log: &Path, field: &str, value: &str) -> io::Result<()> {
    // 从有效 JSON 改动单个字段，而不是写任意垃圾；否则无法覆盖完整性检查。
    let mut record: serde_json::Value = serde_json::from_slice(&fs::read(log)?)?;
    *record.pointer_mut(field).expect("样本必须包含待篡改的字段") = value.into();
    write_sample(log, &serde_json::to_vec(&record)?)
}

#[derive(Clone, Copy, Debug)]
enum Damage {
    Ledger,
    Phase,
    Truncated,
    Marker,
}

fn remove_marker(root: &Path) -> io::Result<()> {
    // SQLite 中只有初始化标志，不是发布日志。单独删除它不应改变缓存文件。
    let db = rusqlite::Connection::open(root.join(DB)).map_err(io::Error::other)?;
    let removed = db.execute("DELETE FROM resource_ledger WHERE id=1", []).map_err(io::Error::other)?;
    assert_eq!(removed, 1, "应当恰好删除已存在的初始化标记");
    Ok(())
}

impl Damage {
    fn apply(self, root: &Path, log: &Path) -> io::Result<()> {
        match self {
            Self::Ledger => edit_record(log, "/intent/new_ledger", "edited"),
            Self::Phase => edit_record(log, "/phase", "manifest"),
            Self::Truncated => write_sample(log, b"{"),
            Self::Marker => remove_marker(root),
        }
    }
}

#[test]
fn refuses_damage_to_the_stored_publication_or_initialization_marker() -> io::Result<()> {
    // 分别篡改原文、阶段和独立持久标志，完整性校验不能被可解析的 JSON 绕过。
    for damage in [Damage::Ledger, Damage::Phase, Damage::Truncated, Damage::Marker] {
        let root = initialized()?;
        let root = root.path();
        worker::interrupt_at(root, PROTON, probe::MANIFEST)?.kill()?;
        let log = root.join(LOG);
        damage.apply(root, &log)?;
        let damaged = fs::read(&log)?;
        assert!(open_at(root).is_err(), "{damage:?}");
        assert_eq!(ledger(root)?.version(PROTON)?, Some(INITIAL_VERSION));
        // 错误不是已消费的意图：拒绝恢复后仍可取回相同的损坏样本。
        assert_sample(&log, &damaged)?;
    }
    Ok(())
}

#[test]
fn refuses_same_version_edits_and_newer_outside_publications() -> io::Result<()> {
    // 两个场景分别验证 SHA-256 判定和禁止覆盖外部更高版本。
    for version in [NEW_VERSION, Legacy(5)] {
        let mut different = candidate(PROTON, version)?;
        different.extend_from_slice(b"\n# outside edit\n");
        let root = reject_changed_file(PROTON, probe::MANIFEST, (PROTON, &different))?;
        // 两种内容都可解析，甚至版本可相等。恢复依靠字节身份而非版本猜测。
        let actual = fs::read(root.path().join(ACTIVE).join(PROTON))?;
        assert_eq!(actual, different);
        assert_eq!(ledger(root.path())?.version(PROTON)?, Some(INITIAL_VERSION));
        assert_eq!(log_phase(root.path())?, Some(journal::Phase::Prepared));
    }
    Ok(())
}

#[test]
fn refuses_a_confirmed_rename_that_has_been_reverted() -> io::Result<()> {
    let original = candidate(PROTON, INITIAL_VERSION)?;
    // 两份内容恰好等于旧状态也不能撤销已经持久记账的清单阶段。
    let root = reject_changed_file(PROTON, probe::MANIFEST_PHASE, (PROTON, &original))?;
    assert_eq!(active_version(root.path(), PROTON)?, Some(INITIAL_VERSION));
    assert_eq!(ledger(root.path())?.version(PROTON)?, Some(INITIAL_VERSION));
    assert_eq!(log_phase(root.path())?, Some(journal::Phase::Manifest));
    Ok(())
}

#[test]
fn refuses_to_complete_an_index_whose_child_became_inconsistent() -> io::Result<()> {
    let newer = candidate(PROTON, NEW_VERSION)?;
    // 索引已改名，但其子项不符合账本。没有业务读者能获取错误的整体版本。
    let root = reject_changed_file(INDEX, probe::MANIFEST, (PROTON, &newer))?;
    assert_eq!(active_version(root.path(), INDEX)?, Some(NEW_VERSION));
    assert_eq!(ledger(root.path())?.version(INDEX)?, Some(INITIAL_VERSION));
    assert_eq!(log_phase(root.path())?, Some(journal::Phase::Prepared));
    Ok(())
}

fn reject_changed_file(target: &str, checkpoint: &str, (edited_path, bytes): (&str, &[u8])) -> io::Result<tempfile::TempDir> {
    // 变更来自正式锁协议之外，测试在进程被杀后直接编辑文件以留下可复现证据。
    let root = initialized()?;
    worker::interrupt_at(root.path(), target, checkpoint)?.kill()?;
    write_sample(&root.path().join(ACTIVE).join(edited_path), bytes)?;
    match open_at(root.path()) {
        Err(error) => assert_eq!(error.kind(), io::ErrorKind::InvalidData),
        Ok(_) => panic!("有外部修改时不应暴露业务 Store"),
    }
    Ok(root)
}

#[test]
fn refuses_to_change_files_if_the_cache_cannot_commit_the_intent() -> io::Result<()> {
    let root = initialized()?;
    let mut store = open_at(root.path())?;
    let cache = root.path().join("cache/resource");
    let permissions = deny_staging(&cache, probe::RECORD_STAGED)?;
    let failed = journal::publish(&mut store, PROTON, (&candidate(PROTON, NEW_VERSION)?, NEW_VERSION));
    fs::set_permissions(&cache, permissions)?;
    assert_eq!(failed.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    // 日志是第一道提交点，失败时活动名字与已登记版本都保留原值。
    assert_eq!(active_version(root.path(), PROTON)?, Some(INITIAL_VERSION));
    assert_eq!(ledger(root.path())?.version(PROTON)?, Some(INITIAL_VERSION));
    assert_eq!(log_phase(root.path())?, None);
    Ok(())
}

fn reject_link(root: &Path) -> io::Result<()> {
    // 正常打开和强制结清是两个不同入口；
    // 任何一个都不能把别名当私有恢复记录。
    assert!(open_at(root).is_err());
    assert!(journal::discard(&locked(root)?).is_err());
    Ok(())
}

fn probe_links(root: &Path, log: &Path) -> io::Result<()> {
    // 两种别名指向同一个外部样本；两轮之间仅移除测试自己创建的目录项。
    let outside = root.join("outside");
    write_sample(&outside, b"outside")?;
    std::os::unix::fs::symlink(&outside, log)?;
    reject_link(root)?;
    assert!(log.is_symlink());
    fs::remove_file(log)?;
    fs::hard_link(&outside, log)?;
    reject_link(root)?;
    assert_sample(&outside, b"outside")?;
    fs::remove_file(log)
}

#[test]
fn rejects_oversized_and_redirected_recovery_files() -> io::Result<()> {
    let root = initialized()?;
    let root = root.path();
    let log = root.join(LOG);
    probe_links(root, &log)?;
    check_oversized_record(root, &log)
}

fn check_oversized_record(root: &Path, log: &Path) -> io::Result<()> {
    // 稀疏文件无需分配巨大的测试数据，恢复也须在读取原文前拒绝。
    File::create_new(log)?.set_len(1 << 30)?;
    assert!(open_at(root).is_err());
    assert_eq!(ledger(root)?.version(PROTON)?, Some(INITIAL_VERSION));
    // 只有私有普通文件允许在整树恢复后强制结清，清除此记录并不依赖 JSON 解码。
    let disk = locked(root)?;
    assert!(journal::exists(&disk)?);
    journal::discard(&disk)?;
    assert!(!journal::exists(&disk)?);
    Ok(())
}
