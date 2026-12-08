//! 从真实暂存和日志落盘处重开，覆盖跨进程恢复与链接拒绝。

use super::{Applied, disk, edit, journal::Journal, model::Rules};
use crate::server::{
    game_install::{manifest::Choice, registry::Installed},
    task_cache,
};
use serde_json::json;
use std::{
    fs::{self, File},
    io,
    os::unix::fs::symlink,
};

fn choice() -> Choice {
    Choice { channel: "cn".into(), quality: "HD".into(), version: "1".into() }
}

fn record() -> Installed {
    Installed {
        game_id: "sample".into(),
        job_id: 7,
        folder: "Example".into(),
        channel: "cn".into(),
        quality: "HD".into(),
        version: "1".into(),
        plan_sha256: "a".repeat(64),
        entry: "Game.exe".into(),
    }
}

fn roots() -> io::Result<(tempfile::TempDir, File, File)> {
    let temp = tempfile::tempdir()?;
    let root = File::open(temp.path())?;
    let game = task_cache::child(&root, "game".as_ref())?;
    let store = task_cache::child(&root, "backup".as_ref())?;
    Ok((temp, game, store))
}

#[test]
fn scoped_rules_validate_paths_even_in_another_channel() -> io::Result<()> {
    let choice = choice();
    let launcher = |rule: &str| toml::from_str::<Rules>(rule).map_err(super::invalid)?.required_launcher(&choice);
    // 筛选条件不匹配不会掩盖绝对路径或父目录，
    // 也不会将另一渠道的启动器引入本次安装。
    for rule in ["rules=[{action='launcher', path='../x', channels=['global']}]", "rules=[{action='launcher', path='/x'}]"] {
        assert!(launcher(rule).is_err(), "{rule}");
    }
    assert_eq!(launcher("rules=[{action='launcher', path='x', versions=['2']}]")?, None);
    assert_eq!(launcher("rules=[{action='launcher', path='./tools/boot.exe', qualities=['HD']}]")?.as_deref(), Some("tools/boot.exe"));
    Ok(())
}

#[test]
fn omitted_original_updates_existing_json_field_of_any_type() -> io::Result<()> {
    let rules: Rules = toml::from_str("rules=[{action='set_field', path='sdk.json', format='json', key_path=['channel'], to='205'}]")
        .map_err(super::invalid)?;
    let rule = rules.select(&choice())?.pop().ok_or_else(|| super::invalid("缺少字段修改规则"))?;
    // 只改目标叶值，保留其他字段、BOM 和 Windows 换行。
    let expected = "\u{feff}{ \"channel\": \"205\", \"other\": 7 }\r\n";
    for original in ["17", "null", r#"{"old":true}"#, r#""205""#] {
        let input = format!("\u{feff}{{ \"channel\": {original}, \"other\": 7 }}\r\n");
        assert_eq!(edit::apply(&rule, &input)?, expected);
    }
    // 省略原值只取消比较，不能创建字段或修补无效文档。
    assert!(edit::apply(&rule, r#"{"other":7}"#).is_err());
    assert!(edit::apply(&rule, r#"{"channel":17,"other":}"#).is_err());
    Ok(())
}

#[test]
fn steam_deck_rule_rejects_arbitrary_environment() -> io::Result<()> {
    let rules: Rules = toml::from_str("rules=[{action='steam_deck', env={example='1'}}]").map_err(super::invalid)?;
    assert!(rules.select(&choice()).is_err());
    Ok(())
}

#[test]
fn literal_field_can_match_explicit_null() -> io::Result<()> {
    let rule = serde_json::from_value(json!({"action":"set_field", "format":"json", "path":"sdk.json",
        "key_path":["channel"], "from":null, "to":"205"}))?;
    assert_eq!(edit::apply(&rule, r#"{"channel":null}"#)?, r#"{"channel":"205"}"#);
    // 显式 null 仍是一个具体的比较值，不匹配其他假值。
    assert!(edit::apply(&rule, r#"{"channel":false}"#).is_err());
    Ok(())
}

#[test]
fn interruption_recovers_only_original_or_target_content() -> io::Result<()> {
    let (temp, game, store) = roots()?;
    let row = record();
    // .disable 已落盘、后续目标尚未发布时宕机，
    // 磁盘回执仍有两份原件和全部目标。
    let mut pending = Journal::new(&row, "b".repeat(64));
    for name in ["first", "second"] {
        let staged = temp.path().join("game").join(name);
        let prepared = fs::write(&staged, name);
        prepared.map_err(|e| io::Error::new(e.kind(), format!("准备 {name}：{e}")))?;
        pending.disable((&game, &store), name)?;
    }
    pending.seal((&game, &store))?;
    // 在提交点直接执行第一项改名，后续步骤由全新载入的日志完成。
    disk::move_file(&game, "first", "first.disable")?;
    let mut reopened = Journal::load(&store, &row)?.ok_or_else(|| super::invalid("缺少待恢复回执"))?;
    reopened.apply((&game, &store))?;
    assert!(temp.path().join("game/second.disable").is_file());
    // 重启后同样可完整还原，不依赖当前资源包或仍活跃的下载服务。
    reopened.restore((&game, &store))?;
    for name in ["first", "second"] {
        let restored = fs::read(temp.path().join("game").join(name))?;
        assert_eq!(restored, name.as_bytes());
    }
    Ok(())
}

#[test]
fn legacy_receipt_keeps_its_launcher_without_steam_deck() -> io::Result<()> {
    let (temp, game, store) = roots()?;
    let row = record();
    let path = "Launch.exe";
    let prepared = fs::write(temp.path().join("game").join(path), b"wrapper");
    prepared.map_err(|err| io::Error::new(err.kind(), format!("准备旧版包装器：{err}")))?;
    let original = disk::capture(&game, path, Some(&store))?;
    task_cache::save(
        &store,
        "receipt.json".as_ref(),
        &json!({"plan":row.plan_sha256, "revision":"legacy", "phase":"Applied", "launcher":path,
            "order":[path], "files":{"Launch.exe":{"before":original, "after":original}}}),
    )?;
    // 老回执没有环境字段，仍要识别并核对其原有包装器。
    let saved = Journal::load(&store, &row)?.ok_or_else(|| super::invalid("缺少旧版测试回执"))?;
    let state = Applied { saved, store };
    // 旧回执能证明路径仍被登记，不能把它猜成安装或修改动作。
    let preview = state.preview();
    assert_eq!(preview["paths"], json!([path]));
    assert_eq!(preview["rules"], json!([]));
    assert_eq!(state.launch(&game)?, (Some(path.to_owned()), false));
    Ok(())
}

#[test]
fn linked_parent_cannot_redirect_an_install_write() -> io::Result<()> {
    let (_temp, game, store) = roots()?;
    // 目标即使尚不存在也必须逐级验证父目录，
    // 不会在链接指向的目录创建文件。
    let outside = tempfile::tempdir()?;
    symlink(outside.path(), crate::server::filesystem::descriptor(&game).join("link"))?;
    let blob = disk::text_blob(&store, "test", 0o600)?;
    assert!(disk::publish((&game, &store), "link/Hello.exe", Some(&blob)).is_err());
    assert!(!outside.path().join("Hello.exe").exists());
    Ok(())
}
