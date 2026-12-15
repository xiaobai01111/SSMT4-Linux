//! 在独立配置根检查作用域、凭据保留以及无效原件的见证。

use super::*;
use crate::server::{config::read_settings, metadata::Snapshot};
use std::{fs, io::Write};

// 每个恢复测试有独立配置根，防止真实用户配置参与读写。
fn game_fixture(contents: &[u8]) -> io::Result<tempfile::TempDir> {
    let config = tempfile::tempdir()?;
    fs::create_dir(config.path().join("games"))?;
    fs::File::create_new(config.path().join("games/demo.conf"))?.write_all(contents)?;
    Ok(config)
}

// 后续编辑与真实写者一样替换夹具正文；若写入失败，报告具体的文件位。
fn replace_fixture(path: &std::path::Path, contents: impl AsRef<[u8]>) -> io::Result<()> {
    let written = fs::write(path, contents);
    written.map_err(|error| io::Error::new(error.kind(), format!("无法更新配置测试夹具 {}：{error}", path.display())))
}

fn observe_demo(games: &fs::File) -> io::Result<observation::Live> {
    observation::Live::observe(games, "demo.conf".as_ref(), Scope::Game("demo")).map(|live| live.expect("游戏配置夹具应当仍在原文件位"))
}

// 测试只改变归档载荷；活动文件始终由相同的稳定键定位。
fn demo_candidate(value: Value) -> Item {
    Item { kind: GAME.into(), key: "demo".into(), value }
}

fn assert_stale(error: io::Error) {
    assert_eq!(crate::UiIssue::from_io(&error).map(|issue| issue.code), Some("METADATA_REPORT_STALE"));
}

#[test]
// 旧版游戏配置仍通过正式迁移映射，密钥和待迁入数据库的档案不会进入快照。
fn legacy_projection_migrates_without_archiving_credentials() -> io::Result<()> {
    let scope = Scope::Game("demo");
    let (old, migrated) = read_settings(
        scope,
        "version=1\ngame_id=demo\ndirectory=/fixtures\napi_token=token-one\nlaunch_args=--password token-two\nprofile_json={}\n",
    )?;
    assert!(migrated);
    let projected = value(scope, &old).unwrap();
    assert_eq!(projected["fields"], json!({"install_dir":"/fixtures"}));
    assert_eq!(projected["needsConfiguration"], json!(["api_token", "launch_args"]));
    Ok(())
}

#[test]
fn projection_distinguishes_absent_and_explicitly_empty_fields() -> io::Result<()> {
    let scope = Scope::Game("demo");
    // 不给缺失值补默认字段；空字符串仍是明确的用户配置。
    let project = |text| read_settings(scope, text).map(|(fields, _)| value(scope, &fields));
    assert_ne!(project("version=2\ngame_id=demo\n")?, project("version=2\ngame_id=demo\ninstall_dir=\n")?);
    Ok(())
}

#[test]
// 覆盖正常文件时，两个断言分别核对新配置与同卷保全的未脱密原字节。
fn restore_keeps_live_secrets_and_raw_originals() -> io::Result<()> {
    let current = "version=2\ngame_id=demo\nquality=old\napi_key=private\n";
    let config = game_fixture(current.as_bytes())?;
    let games = fs::File::open(config.path().join("games"))?;
    let witness = observe_demo(&games)?.witness;
    let root = fs::File::open(config.path())?;
    let candidate = demo_candidate(json!({"formatVersion":1,"scope":"demo","fields":{"quality":"new"},"needsConfiguration":[]}));
    restore(&root, (&candidate, (Some(&witness), None)), |_| Ok(()))?;
    // 核对规范化后的原始文本，不能用解析后的结果掩盖编码或凭据丢失。
    let games = config.path().join("games");
    assert_eq!(fs::read_to_string(games.join("demo.conf"))?, "version = 3\ngame_id = \"demo\"\napi_key = \"private\"\nquality = \"new\"\n");
    let archive = fs::read_dir(games)?
        .collect::<io::Result<Vec<_>>>()?
        .into_iter()
        .find(|e| e.file_name().to_string_lossy().starts_with(".ssmt4-recovery-"))
        .unwrap();
    assert_eq!(fs::read_to_string(archive.path().join("demo.conf"))?, current);
    Ok(())
}

#[test]
// 现场损坏、旧版本有效备份和错位备份同时存在时，候选仍按作用域独立判断。
fn damaged_live_config_has_a_witness_and_only_valid_backups_are_offered() -> io::Result<()> {
    const DAMAGED: &[u8] = b"version=2\ngame_id=demo\nquality=old\nquality=new\n";
    let config = game_fixture(DAMAGED)?;
    let games = config.path().join("games");
    // 两份备份都能读到字节；只接受内容身份与文件名一致的一份。
    replace_fixture(&games.join("demo.bak"), b"version=1\ngame_id=demo\ndirectory=/fixtures\n")?;
    replace_fixture(&games.join("wrong.bak"), b"version=2\ngame_id=other\n")?;
    // 扫描只能记录见证与备份；损坏原件不得因读取而被修复或替换。
    let mut snapshot = Snapshot::default();
    capture(config.path(), config.path(), &mut snapshot)?;
    assert!(snapshot.items.is_empty());
    assert_eq!(snapshot.backups.len(), 1);
    assert_eq!(snapshot.backups[0].value["fields"]["install_dir"], "/fixtures");
    assert!(snapshot.witnesses.contains_key(&(GAME.into(), "demo".into())));
    let untouched = fs::read(games.join("demo.conf"))?;
    assert_eq!(untouched, DAMAGED);
    Ok(())
}

#[test]
fn preflight_does_not_create_games_and_rejects_a_new_live_file() -> io::Result<()> {
    let config = tempfile::tempdir()?;
    let root = fs::File::open(config.path())?;
    let item = demo_candidate(json!({"formatVersion":1,"scope":"demo","fields":{"quality":"trusted"}}));
    let probe = || preflight_write(&root, (&item, Some(ABSENT)), &mut Default::default());
    probe()?;
    let games = config.path().join("games");
    assert!(!games.exists());

    // 同一缺失确认不能覆盖后来首次出现的游戏配置。
    fs::create_dir(&games)?;
    let live = "version=2\ngame_id=demo\nquality=changed\n";
    replace_fixture(&games.join("demo.conf"), live)?;
    assert_stale(probe().expect_err("the selected absence is no longer true"));
    assert_eq!(fs::read_to_string(games.join("demo.conf"))?, live);
    Ok(())
}

#[test]
fn historical_archive_rejects_non_field_roles_and_deletion() {
    let mut item = demo_candidate(json!({"formatVersion":1,"scope":"demo","fields":{"quality":"low"},"needsConfiguration":["api_key"]}));
    assert!(validate_previous(&item).is_ok());
    // 角色只接受不参与载荷写入的字段，不能是凭据明文或重复的公开字段。
    for role in ["https://name:private@example.test", "quality"] {
        item.value["needsConfiguration"] = json!([role]);
        assert!(validate_previous(&item).is_err());
    }
    item.value = json!({"formatVersion":1,"deleted":true});
    assert!(validate_previous(&item).is_err());
}

#[test]
fn previous_restore_rejects_changes_outside_the_public_projection() -> io::Result<()> {
    let original = "version=2\ngame_id=demo\nquality=old\napi_key=private\n";
    let config = game_fixture(original.as_bytes())?;
    let root = fs::File::open(config.path())?;
    let games = fs::File::open(config.path().join("games"))?;
    let path = config.path().join("games/demo.conf");
    let item = demo_candidate(json!({"formatVersion":1,"scope":"demo","fields":{"quality":"known"},"needsConfiguration":["api_key"]}));
    let before = observe_demo(&games)?;
    let selected = previous_witness(&root, &item, Some(&before.witness))?;
    let replacement = original.replace("private", "rotated");
    // 仅轮换凭据，公开投影不变，但不能沿用对完整原件的授权。
    replace_fixture(&path, &replacement)?;
    let after = observe_demo(&games)?;
    assert_eq!(before.projection, after.projection);
    assert_stale(
        restore(&root, (&item, (Some(&after.witness), Some(&selected))), |_| {
            panic!("changed bytes must be rejected before issuing a preservation ticket")
        })
        .expect_err("historical restore cannot reuse stale raw consent"),
    );
    assert_eq!(fs::read_to_string(path)?, replacement);
    Ok(())
}
