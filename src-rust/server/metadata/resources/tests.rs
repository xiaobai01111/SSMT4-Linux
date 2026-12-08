//! 用临时目录核对活动账本、排除认证信息及游戏包内媒体不参与还原。

use super::*;
use crate::server::resource_version::ResourceVersion;
use crate::server::{metadata::Snapshot, resource_updater::ledger::Ledger};
use serde_json::json;
use std::fs;

// 写入失败时标明是哪个夹具，避免把环境或权限错误误判为恢复逻辑失败。
fn write_fixture(path: &Path, bytes: impl AsRef<[u8]>) -> io::Result<()> {
    let written = fs::write(path, bytes);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法写入资源测试夹具 {}：{error}", path.display())))
}

#[test]
fn resource_tree_uses_ledger_and_preserves_only_valid_paths() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    for dir in ["resource", "Proton"] {
        fs::create_dir(data.path().join(dir))?;
    }
    // 用同一份总索引和账本绑定子清单，随后只修改活动清单的版本。
    write_fixture(&data.path().join(INDEX), "version=1\nfiles=['Proton/sources.toml']\n")?;
    write_fixture(&data.path().join("Proton/sources.toml"), "version=2\nsources=[]\n")?;
    let mut ledger = Ledger::new(ResourceVersion::Legacy(1));
    ledger.set_version("Proton/sources.toml", ResourceVersion::Legacy(2))?;
    write_fixture(&data.path().join(PACKAGE), ledger.to_bytes()?)?;
    let dir = open_existing(data.path())?;
    let value = tree_value(&dir, None)?.unwrap();
    assert_eq!(value["manifests"]["Proton/sources.toml"]["version"], 2);
    write_fixture(&data.path().join("Proton/sources.toml"), "version=3\nsources=[]\n")?;
    assert!(tree_value(&dir, None).is_err());
    Ok(())
}

#[test]
fn authenticated_sources_are_not_persisted_or_transferred_between_sources() {
    let mut archived = json!({"sources":[{"id":"one","url":"https://example.org/?access_token=secret"}]});
    let current = archived.clone();
    // 归档只留角色，不能把 URL 的查询参数保存为恢复值或搬给另一个来源。
    let mut roles = Vec::new();
    redact(&mut archived, "manifest", &mut roles);
    assert_eq!(roles, ["manifest/sources/0/url"]);
    assert_eq!(archived.pointer("/sources/0/url"), None);
    assert!(merge_credentials(&mut json!({"sources":[{"id":"two"}]}), current.clone()).is_err());
    // 同一来源可保留现场凭据，恢复值本身始终不提供该凭据。
    merge_credentials(&mut archived, current.clone()).unwrap();
    assert_eq!(archived, current);
}

#[test]
fn restores_local_package_metadata_without_replacing_media() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let package = data.path().join("resource/Game/Demo");
    fs::create_dir_all(package.join("manifests"))?;
    let valid = "type='game'\nid='demo'\ngame='Demo'\nversion=7\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n";
    // 归档只收录可编辑清单，目录中的图标仍由本地游戏包提供。
    write_fixture(&package.join("sources.toml"), valid)?;
    write_fixture(&package.join("manifests/index.json"), br#"{"targets":[]}"#)?;
    let icon = b"\x89PNG\r\n\x1a\nlocal-media";
    write_fixture(&package.join("icon.png"), icon)?;
    let mut snapshot = Snapshot::default();
    capture(data.path(), data.path(), &mut snapshot)?;
    let item = snapshot.items.into_iter().find(|item| item.kind == GAME).unwrap();
    assert!(!item.value.to_string().contains("local-media"));
    write_fixture(&package.join("sources.toml"), "broken")?;
    restore(&open_existing(data.path())?, (&item, None), |_| Ok(()))?;
    // 发布返回后应立即能取得资源共享锁，无需等待其他进程关闭描述符。
    let mut actual = Snapshot::default();
    capture(data.path(), data.path(), &mut actual)?;
    assert_eq!(actual.items[0].value, item.value);
    let restored_icon = fs::read(package.join("icon.png"))?;
    assert_eq!(restored_icon, icon);
    fs::remove_file(package.join("icon.png"))?;
    // 缺少原包媒体时，不能把保留的元数据当作完整游戏包来恢复。
    assert!(preflight(data.path(), data.path(), &item).is_err());
    Ok(())
}

#[test]
fn program_write_preflight_leaves_missing_directories_to_publisher() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let item = Item { kind: PROGRAM.into(), key: "program".into(), value: program_value(b"version = '1.0.0'\nsources = []\n")? };
    let root = data.path().join("resource");
    preflight_write(data.path(), &item, &mut StageBudget::default())?;
    assert!(!root.exists());
    fs::create_dir(&root)?;
    preflight_write(data.path(), &item, &mut StageBudget::default())?;
    assert!(!root.join("SSMT4-Linux").exists());
    restore(&open_existing(data.path())?, (&item, None), |_| Ok(()))?;
    let published = fs::read(root.join(PROGRAM_PATH))?;
    assert_eq!(program_value(&published)?, item.value);
    Ok(())
}
