//! 覆盖共享开关、导入器选项和安装任务三个独立的持久化范围。

use super::sources::parse_importers;
use super::{Change, Options, configured_game, database, importers, requested_change, save, snapshot};
use anyhow::Context;
use serde_json::json;
use std::fs;

// 通用资源库与游戏导入器可以共存，但只有后者有设置和任务信息。
const SOURCES: &str = r#"
    version = 2
    [[sources]]
    id = "library"
    name = "Library"
    repo = "example/library"
    [[sources]]
    id = "a"
    name = "A"
    repo = "example/a"
    game_id = "game-a"
    [[sources]]
    id = "b"
    name = "B"
    repo = "example/b"
    game_id = "game-b"
"#;

#[test]
fn migoto_keeps_settings_and_installation_ids_in_their_own_scopes() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let db = database::Database::open_at(&root.path().join("test.sqlite3"))?;
    let db = db.read_connection()?;
    let load = |id| configured_game((db, id), || Ok(root.path().into()));
    // 用不可调用的目录提供者证明关闭分支不访问活动资源。
    let disabled = |id| configured_game((db, id), || panic!("disabled must not read resources"));
    // 新库默认关闭，且缺少清单不会产生预设导入器。
    assert!(disabled("game-a")?.is_none());
    assert!(importers(root.path())?.is_empty());
    let dir = root.path().join("resource/3DMigoto");
    fs::create_dir_all(&dir)?;
    let written = fs::write(dir.join("sources.toml"), SOURCES);
    written.context("写入测试来源清单")?;
    let mapped = importers(root.path())?;
    assert_eq!(mapped.len(), 2);
    let stored = |id: &str, delay| Change::Importer { importer: id.into(), settings: Options { delay, ..Options::default() } };
    // 关闭启动不阻止保存；覆盖一个导入器不能影响另一个。
    save(db, &mapped, stored("a", 10))?;
    save(db, &mapped, stored("b", 20))?;
    save(db, &mapped, stored("a", 30))?;
    assert!(save(db, &mapped, stored("library", 40)).is_err());
    assert!(disabled("game-a")?.is_none());
    // 启用后按游戏 ID 严格选择对应导入器，不为陌生游戏回退。
    save(db, &mapped, Change::Global { enabled: true })?;
    assert_eq!(load("game-a")?.map(|(_, options)| options.delay), Some(30));
    assert_eq!(load("game-b")?.map(|(_, options)| options.delay), Some(20));
    assert!(load("unknown-game").is_err());
    // 游戏名称来自资源登记，与安装记录分开；任务号仍以完整的十进制字符串回传。
    db.execute_batch(
        "INSERT INTO game_installations
        (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
        VALUES ('game-a',9007199254740993,'body','test','test','1','game.exe',printf('%064d',0))",
    )?;
    let registered = db.execute(
        "INSERT INTO game_resources
        (id,folder,name,config_version,catalog,icon,background,channels,default_channel,default_quality,revision)
        VALUES ('game-b','demo','测试游戏',1,'catalog.json','icon.webp','','[]','test','test','test')",
        [],
    );
    registered.context("登记带显示名称的测试游戏")?;
    save(db, &mapped, Change::Global { enabled: false })?;
    fs::remove_file(dir.join("sources.toml"))?;
    assert!(disabled("game-a")?.is_none());
    let status = serde_json::to_value(snapshot(db, root.path().into(), mapped)?)?;
    assert_eq!(status["enabled"], false);
    let unregistered = &status["importers"][0];
    let name = unregistered.get("gameName");
    assert!(name.is_none());
    assert_eq!(unregistered["gameId"], "game-a");
    assert_eq!(unregistered["taskId"], "9007199254740993");
    assert_eq!(unregistered["options"]["delay"], 30);
    // 未安装项不发送空任务 ID，但仍保留自己的选项。
    let uninstalled = &status["importers"][1];
    assert_eq!(uninstalled["gameName"], "测试游戏");
    let task = uninstalled.get("taskId");
    assert!(task.is_none());
    assert_eq!(uninstalled["options"]["delay"], 20);
    Ok(())
}

#[test]
fn migoto_rejects_ambiguous_source_mappings() {
    // 重复绑定和不规范 ID 都必须在任何导入器被选中前拒绝。
    let duplicate = SOURCES.replace("game-b", "game-a");
    assert!(parse_importers(duplicate.as_bytes()).is_err());
    let upper = SOURCES.replace("id = \"b\"", "id = \"B\"");
    assert!(parse_importers(upper.as_bytes()).is_err());
}

#[test]
fn migoto_only_accepts_valid_settings_changes() -> anyhow::Result<()> {
    let args = ["save".into()];
    let save_request = |value| requested_change(&args, serde_json::to_vec(&value).unwrap().as_slice());
    // 严格区分全局和导入器载荷，不允许混入另一种写入的键。
    assert!(save_request(json!({"enabled": true})).is_ok());
    assert!(save_request(json!({"enabled": true, "importer": "a"})).is_err());
    let mut options = serde_json::to_value(Options::default())?;
    assert!(save_request(json!({"importer": "a", "settings": options})).is_ok());
    // Bridge 超时换算不能溢出；任务 ID 只由安装登记提供。
    options["timeout"] = json!(2_147_484);
    assert!(save_request(json!({"importer": "a", "settings": options})).is_err());
    options["timeout"] = json!(60);
    options["taskId"] = json!("5");
    assert!(save_request(json!({"importer": "a", "settings": options})).is_err());
    // 合法 JSON 后的大量空格也必须计入 stdin 的字节上限。
    let mut body = br#"{"enabled":true}"#.to_vec();
    body.resize(64 * 1024, b' ');
    let accepted = requested_change(&args, body.as_slice());
    assert!(accepted.is_ok());
    body.push(b' ');
    let rejected = requested_change(&args, body.as_slice());
    assert!(rejected.is_err());
    Ok(())
}
