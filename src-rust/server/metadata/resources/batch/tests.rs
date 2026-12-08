//! 只使用自有发布产物和合成旧格式、缺失或不匹配的凭据。

use super::{journal::snapshot, *};
use crate::server::resource_version::ResourceVersion;
use crate::server::{
    filesystem::descriptor,
    metadata::resources::{INDEX, PACKAGE, TREE, tree_value},
    resource_updater::ledger::Ledger,
};
use std::{fs, os::unix::fs::MetadataExt, path::Path};

fn staged_tree() -> io::Result<(tempfile::TempDir, Item, Vec<u8>)> {
    let temp = tempfile::tempdir()?;
    let root = File::open(temp.path())?;
    fs::create_dir(temp.path().join("resource"))?;
    let replace = |path, bytes: &[u8]| fs::write(temp.path().join(path), bytes);
    // 模拟恢复新基线到仍保留旧整数清单的目录；暂存文本必须保留版本类型。
    replace(INDEX, b"version=\"1.0.0\"\nfiles=[]\n")?;
    replace(PACKAGE, &Ledger::new(ResourceVersion::SemVer([1, 0, 0])).to_bytes()?)?;
    let item = Item { kind: TREE.into(), key: "tree".into(), value: tree_value(&root, None)?.unwrap() };
    fs::create_dir(temp.path().join("Proton"))?;
    replace("Proton/sources.toml", b"version=2\nsources=[]\n")?;
    replace(INDEX, b"version=1\nfiles=['Proton/sources.toml']\n")?;
    let mut ledger = Ledger::new(ResourceVersion::Legacy(1));
    ledger.set_version("Proton/sources.toml", ResourceVersion::Legacy(2))?;
    let legacy = ledger.to_bytes()?;
    replace(PACKAGE, &legacy)?;
    Ok((temp, item, legacy))
}

// 比较磁盘字节而非解码后的值；输出路径可区分别名与独立副本。
fn assert_bytes(path: &Path, expected: &[u8]) -> io::Result<()> {
    let actual = fs::read(path)?;
    assert_eq!(actual, expected, "{}", path.display());
    Ok(())
}

fn unexpected_registration(_: &Ticket) -> io::Result<()> {
    Err(io::Error::other("unexpected registration"))
}

// 两类重试都从生产登记路径获取真实票据，再模拟各自的中断现场。
fn issued(root: &File, item: &Item) -> io::Result<(Ticket, (File, journal::Journal, journal::Phase))> {
    let ticket = snapshot(root, item)?;
    let staged = journal::load(root, item, &ticket)?;
    Ok((ticket, staged))
}

#[test]
fn resumes_and_archives_only_the_issued_resource_files() -> io::Result<()> {
    let (temp, item, legacy) = staged_tree()?;
    let (encoded, archive_name) = {
        let root = File::open(temp.path())?;
        let (ticket, (stage, journal, phase)) = issued(&root, &item)?;
        assert!(phase == journal::Phase::Prepared);
        journal::activate(&root, &item, &journal)?;
        let mut entries = journal.files.iter().enumerate();
        // 正常发布本批的一次删除和一次写入，然后关闭全部句柄。
        let deletion = entries.next().unwrap();
        assert_eq!(deletion.1.path, "Proton/sources.toml");
        publish_one((&root, &stage), &item, deletion)?;
        let index = entries.next().unwrap();
        assert_eq!(index.1.path, INDEX);
        publish_one((&root, &stage), &item, index)?;
        (serde_json::to_vec(&ticket)?, journal.archive)
    };
    // 只交接序列化后的票据；恢复时重新打开活动卷和批次目录。
    let root = File::open(temp.path())?;
    let ticket = serde_json::from_slice(&encoded)?;
    // 活动日志中只完成了一部分，账本此时仍是旧版本。
    assert!(!check(&root, &item, (&ticket, false))?);
    assert_bytes(&temp.path().join(PACKAGE), &legacy)?;
    assert!(!temp.path().join("Proton/sources.toml").exists());

    let mut synthetic: serde_json::Value = serde_json::from_slice(&encoded)?;
    synthetic["record"] = "unissued-record".into();
    let mismatch = serde_json::from_value(synthetic)?;
    // 改了记录摘要的假票据不能接管活动槽；无票据也不得再发起一次。
    assert!(check(&root, &item, (&mismatch, false)).is_err());
    assert!(apply(&root, (&item, None), unexpected_registration).is_err());
    assert_bytes(&temp.path().join(PACKAGE), &legacy)?;

    apply(&root, (&item, Some(&ticket)), unexpected_registration)?;
    assert!(check(&root, &item, (&ticket, false))?);
    assert!(check(&root, &item, (&mismatch, false)).is_err());
    let archive = temp.path().join(archive_name);
    assert_bytes(&archive.join("before-2"), &legacy)?;
    let removed = fs::read(archive.join("removed-0"))?;
    assert_bytes(&archive.join("before-0"), &removed)?;
    let published = fs::read(temp.path().join(INDEX))?;
    assert_bytes(&archive.join("after-1"), &published)?;
    // 发布文件与归档候选字节相同，但通过公开路径不能修改私有副本。
    assert_ne!(fs::metadata(archive.join("after-1"))?.ino(), fs::metadata(temp.path().join(INDEX))?.ino());
    assert_eq!(tree_value(&root, None)?, Some(item.value));
    Ok(())
}

// 模拟旧日志只保有独立候选副本，不记录也没有用于发布的 inode。
fn replace_with_legacy_journal(stage: &File, journal: &journal::Journal) -> io::Result<Vec<u8>> {
    let mut legacy = serde_json::to_value(journal)?;
    legacy["version"] = 2.into();
    for (index, value) in legacy["files"].as_array_mut().unwrap().iter_mut().enumerate() {
        let publication = value.as_object_mut().unwrap().remove("publication").unwrap();
        if !publication.is_null() {
            fs::remove_file(descriptor(stage).join(format!("publish-{index}")))?;
        }
    }
    let encoded = serde_json::to_vec(&legacy)?;
    let path = descriptor(stage).join("journal.json");
    let written = fs::write(&path, &encoded);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法替换旧测试日志 {}：{error}", path.display())))?;
    Ok(encoded)
}

#[test]
fn leaves_legacy_resource_journal_and_originals_intact_after_reopen() -> io::Result<()> {
    let (temp, item, legacy) = staged_tree()?;
    let encoded = {
        let root = File::open(temp.path())?;
        let (_, (stage, journal, _)) = issued(&root, &item)?;
        let encoded = replace_with_legacy_journal(&stage, &journal)?;
        journal::activate(&root, &item, &journal)?;
        encoded
    };
    // 旧进程的句柄均已释放，拒绝依据磁盘日志和票据，而非进程内状态。
    let root = File::open(temp.path())?;
    let slot = temp.path().join(".ssmt4-manifests-restore");
    // 旧日志不授予发布权，也不能因拒绝发布而丢弃仍在活动槽内的备份。
    assert!(apply(&root, (&item, None), unexpected_registration).is_err());
    assert_bytes(&slot.join("journal.json"), &encoded)?;
    assert_bytes(&slot.join("before-2"), &legacy)?;
    assert_bytes(&temp.path().join(PACKAGE), &legacy)?;
    assert_bytes(&temp.path().join("Proton/sources.toml"), b"version=2\nsources=[]\n")?;
    Ok(())
}
