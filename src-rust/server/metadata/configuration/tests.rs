//! 在独立配置根检查作用域、凭据保留以及无效原件的见证。

use super::*;
use crate::server::{config::read_settings, metadata::Snapshot};
use std::{fs, io::Write};

// 每个恢复测试有独立配置根，防止真实用户配置参与读写。
fn global_fixture(contents: &[u8]) -> io::Result<tempfile::TempDir> {
    let config = tempfile::tempdir()?;
    fs::File::create_new(config.path().join("global.conf"))?.write_all(contents)?;
    Ok(config)
}

#[test]
// 旧版字段通过正式迁移映射；未写语言与显式选择默认语言必须不同。
fn projects_legacy_scope_without_defaults_or_credentials() -> io::Result<()> {
    let (old, migrated) =
        read_settings(Scope::Global, "version=1\nlocale=fr\nextra=yes\napi_token=token-one\nlaunch_args=--password token-two\n")?;
    assert!(migrated);
    let projected = value(Scope::Global, &old);
    assert_eq!(projected["fields"], json!({"language":"fr","extra":"yes"}));
    assert_eq!(projected["needsConfiguration"], json!(["api_token", "launch_args"]));
    let (omitted, _) = read_settings(Scope::Global, "version=2\n")?;
    let (explicit, _) = read_settings(Scope::Global, "version=2\nlanguage=zh-CN\n")?;
    assert_ne!(value(Scope::Global, &omitted), value(Scope::Global, &explicit));
    Ok(())
}

#[test]
// 覆盖正常文件时，两个断言分别核对新配置与同卷保全的未脱密原字节。
fn restore_keeps_live_secrets_and_raw_originals() -> io::Result<()> {
    let current = "version=2\nlanguage=de\napi_key=private\n";
    let config = global_fixture(current.as_bytes())?;
    restore(
        config.path(),
        config.path(),
        &Item {
            kind: GLOBAL.into(),
            key: "global".into(),
            value: json!({"formatVersion":1,"scope":"global","fields":{"language":"en"},"needsConfiguration":[]}),
        },
    )?;
    // 核对规范化后的原始文本，不能用解析后的结果掩盖编码或凭据丢失。
    assert_eq!(fs::read_to_string(config.path().join("global.conf"))?, "version=2\napi_key=private\nlanguage=en\n");
    let archive = fs::read_dir(config.path())?
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .find(|e| e.file_name().to_string_lossy().starts_with(".ssmt4-recovery-"))
        .unwrap();
    assert_eq!(fs::read_to_string(archive.path().join("global.conf"))?, current);
    Ok(())
}

#[test]
// 现场损坏、旧版本有效备份和错位备份同时存在时，候选仍按作用域独立判断。
fn damaged_live_config_has_a_witness_and_only_valid_backups_are_offered() -> io::Result<()> {
    const DAMAGED: &[u8] = b"version=2\nlanguage=en\nlanguage=fr\n";
    let config = global_fixture(DAMAGED)?;
    let current = config.path().join("global.conf");
    fs::write(config.path().join("global.bak"), b"version=1\nlocale=ja\n")?;
    fs::create_dir(config.path().join("games"))?;
    fs::write(config.path().join("games/wrong.bak"), b"version=2\ngame_id=other\n")?;
    // 扫描只能记录见证与备份；损坏原件不得因读取而被修复或替换。
    let mut snapshot = Snapshot::default();
    capture(config.path(), config.path(), &mut snapshot)?;
    assert!(snapshot.items.is_empty());
    assert_eq!(snapshot.backups.len(), 1);
    assert_eq!(snapshot.backups[0].value["fields"]["language"], "ja");
    assert!(snapshot.witnesses.contains_key(&(GLOBAL.into(), "global".into())));
    let untouched = fs::read(&current)?;
    assert_eq!(untouched, DAMAGED);
    Ok(())
}
