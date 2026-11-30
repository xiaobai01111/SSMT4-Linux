//! 验证跨卷往返不会移动固定目录、改写用户同名文件或在基目录新增同级备份。
use super::{CONTROL, identity, plan, reply, sample, seed};
use serde_json::Value;
use std::{collections::BTreeSet, ffi::OsString, fs, io, path::Path};

// 同时核对父目录、两把锁及已知原件，目录内容相同不代表仍是原 inode。
const FIXED_PATHS: [&str; 8] =
    [".", "locations", "locations/sessions", "locations/metadata-v1", "logs", "logs/custom.log", "Metadata", "Metadata/index.sqlite3"];

fn fixed_identities(root: &Path) -> io::Result<[(u64, u64); FIXED_PATHS.len()]> {
    let mut identities = [(0, 0); FIXED_PATHS.len()];
    for (recorded, path) in identities.iter_mut().zip(FIXED_PATHS) {
        *recorded = identity(&root.join(path))?;
    }
    Ok(identities)
}

// 比较实际条目名，而非硬编码当前 HOME 中必然有几个目录。
fn base_entries(base: &Path) -> io::Result<BTreeSet<OsString>> {
    fs::read_dir(base)?.map(|entry| Ok(entry?.file_name())).collect()
}

// 旧卷备份保留活动数据原件，但不能把固定目录连同内容移走。
fn assert_default_backup(control: &Path) -> io::Result<()> {
    let mut backups = 0;
    for entry in fs::read_dir(control)? {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b".ssmt4-backup-") {
            continue;
        }
        backups += 1;
        let path = entry.path();
        assert!(path.join("electron/profile").is_file());
        for name in ["logs", "Metadata", "locations"] {
            assert!(!path.join(name).try_exists()?);
        }
    }
    assert_eq!(backups, 1);
    Ok(())
}

#[test]
fn restores_default_data_beside_the_same_fixed_logs_and_metadata() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let base = home.path();
    let root = seed(base)?;
    let log = root.join("logs/custom.log");
    let fixed = fixed_identities(&root)?;
    // 目录未换名还不够：仍被引用的对象不能被复制后重新挂到相同路径。
    let before = fs::read_dir(root.join("Metadata/objects"))?
        .map(|entry| {
            let path = entry?.path();
            Ok::<_, io::Error>((identity(&path)?, path))
        })
        .collect::<io::Result<Vec<_>>>()?;
    let siblings = base_entries(base)?;

    // 使用另一文件系统，避免 rename 的快速路径掩盖复制语义。
    let volume = tempfile::tempdir_in("/dev/shm")?;
    let alternate = volume.path().join("new-data");
    fs::create_dir(&alternate)?;
    plan(base, "data", &alternate)?;
    let moved = reply(base, &["storage-bootstrap"])?;
    assert_eq!(moved["error"], Value::Null);
    assert!(!root.join("electron").try_exists()?);
    // 到达新卷与从原卷消失是两个检查；固定目录连副本也不应产生。
    for name in ["logs", "Metadata", "locations"] {
        assert!(!alternate.join(name).try_exists()?);
    }
    assert_eq!(base_entries(base)?, siblings);
    assert_eq!(fixed_identities(&root)?, fixed);
    assert_default_backup(&base.join(CONTROL))?;

    // 第二次迁移必须向含固定目录的原根发布，而不是置换整个根。
    reply(base, &["ui-storage", "set", "data"])?;
    let restored = reply(base, &["storage-bootstrap"])?;
    assert_eq!(restored["error"], Value::Null);
    assert_eq!(restored["active"]["data"].as_str(), root.to_str());
    assert_eq!(restored["active"]["logs"].as_str(), root.join("logs").to_str());
    assert_eq!(base_entries(base)?, siblings);
    assert_eq!(fixed_identities(&root)?, fixed);
    // 版本推进可以回收旧对象，但不能以一个空目录通过 inode 检查。
    let mut unchanged = false;
    for (original, path) in before {
        if path.try_exists()? {
            assert_eq!(identity(&path)?, original);
            unchanged = true;
        }
    }
    assert!(unchanged);
    assert_eq!(fs::read_to_string(log)?, "日志原件");
    assert_eq!(fs::read_to_string(root.join("electron/profile"))?, "会话数据");
    Ok(())
}

// 用同一迁移序列逐个验证保留名称，避免一个冲突掩盖另一个未被识别的冲突。
#[test]
fn copies_custom_fixed_named_directories_between_custom_roots_but_not_back() -> io::Result<()> {
    for name in ["Metadata", "locations"] {
        check_custom_name(name)?;
    }
    Ok(())
}

fn check_custom_name(name: &str) -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let base = home.path();
    let root = seed(base)?;
    let fixed = root.join(name);
    let fixed_id = identity(&fixed)?;
    let old = base.join("custom-data");
    let next = base.join("next-data");
    for dir in [&old, &next] {
        fs::create_dir(dir)?;
    }
    plan(base, "data", &old)?;
    assert_eq!(reply(base, &["storage-bootstrap"])?["error"], Value::Null);
    assert!(!old.join(name).try_exists()?);
    // 同名条目来自用户；从一个自定义根迁到另一个时仍须复制它。
    fs::create_dir(old.join(name))?;
    sample(old.join(name).join("source"), "普通目录")?;
    plan(base, "data", &next)?;
    assert_eq!(reply(base, &["storage-bootstrap"])?["error"], Value::Null);
    let source = next.join(name).join("source");
    assert_eq!(fs::read_to_string(&source)?, "普通目录");
    assert!(!old.try_exists()?);
    // 自定义根在 base 下时，整理停用的卷也不能在 base 新建备份目录。
    assert_eq!(fs::read_dir(base)?.count(), 2);

    // 计划可以保存，但发布不得触碰固定目录，也不得遗弃源数据。
    reply(base, &["ui-storage", "set", "data"])?;
    let failed = reply(base, &["storage-bootstrap"])?;
    assert_eq!(failed["errorCode"], "STORAGE_METADATA_CONFLICT");
    assert_eq!(failed["active"]["data"].as_str(), next.to_str());
    assert_eq!(failed["pending"], true);
    assert_eq!(identity(&fixed)?, fixed_id);
    assert!(!fixed.join("source").try_exists()?);
    assert_eq!(fs::read_to_string(&source)?, "普通目录");
    Ok(())
}
