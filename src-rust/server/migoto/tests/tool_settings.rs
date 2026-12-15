//! 通过实际保存请求和数据库验证工具偏好，不依赖本机安装的游戏。

use super::{Options, SOURCES, database, for_check, importers, requested_change, save};
use crate::server::migoto::MigotoMode;
use anyhow::Context;
use serde_json::json;
use std::fs;

#[test]
fn tool_settings_round_trip_by_game_and_mode() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let dir = root.path().join("resource/3DMigoto");
    fs::create_dir_all(&dir)?;
    fs::write(dir.join("sources.toml"), SOURCES)?;
    let file = root.path().join("launcher.sqlite3");
    let overtone = json!({"language":"en","developer":true});
    // 不存在的目录也能存档，只有所选工具进入预检时才要求磁盘在线。
    let reshade = json!({"logging":false,"performance":true,"format":"jpg","effects":"/offline/shaders",
        "textures":"","screenshots":"","preset":"/offline/my preset.ini"});
    let mut settings = serde_json::to_value(Options::default())?;
    // 旧配置不含新字段。不相干的公共参数必须原样保留。
    let tools = settings.get("tools");
    assert!(tools.is_none());
    settings["arguments"] = json!("--common");
    // 旧数据库仍存 JSON，载入 TOML 默认声明后不能改变已保存字段或强制补齐工具偏好。
    let old = Options::from_stored(Some(settings.to_string()))?;
    assert_eq!(serde_json::to_value(old)?, settings);
    settings["tools"] = json!({"game-a":{"overtone":overtone,"wwmi-dx12":reshade},
        "game-b":{"dx12":{"hunting":0},"zzmidx12":{"hunting":2,"foreground":false}}});
    {
        let db = database::Database::open_at(&file)?;
        let body = serde_json::to_vec(&json!({"importer":"a","settings":settings}))?;
        let change = requested_change(&["save".into()], body.as_slice())?.context("缺少写入请求")?;
        save(db.read_connection()?, &importers(root.path())?, change)?;
    }
    // 重新打开数据库，不能依赖上一份内存快照。启动端只投影当前游戏的一个模式。
    let db = database::Database::open_at(&file)?;
    let (_, saved) = for_check((db.read_connection()?, "game-a"), root.path())?.context("缺少游戏")?;
    assert_eq!(serde_json::to_value(&saved)?, settings);
    let select = |game, mode| saved.tools.selected(game, mode);
    assert_eq!(select("game-a", MigotoMode::try_from("overtone".to_owned()).unwrap()), Some(overtone));
    assert_eq!(select("game-a", MigotoMode::try_from("wwmi-dx12".to_owned()).unwrap()), Some(reshade));
    // 从同一个导入器切回 DX11 或在另一个游戏选择同名工具，都不能拿到上述偏好。
    assert_eq!(select("game-a", MigotoMode::try_from("dx11".to_owned()).unwrap()), None);
    assert_eq!(select("game-a", MigotoMode::try_from("dx12".to_owned()).unwrap()), None);
    assert_eq!(select("game-b", MigotoMode::try_from("overtone".to_owned()).unwrap()), None);
    assert_eq!(select("game-b", MigotoMode::try_from("dx12".to_owned()).unwrap()), Some(json!({"hunting":0})));
    assert_eq!(select("game-b", MigotoMode::try_from("zzmidx12".to_owned()).unwrap()), Some(json!({"hunting":2,"foreground":false})));
    Ok(())
}

#[test]
fn tool_settings_reject_unknown_keys_and_ambiguous_paths() -> anyhow::Result<()> {
    // 配置恢复与保存都要拒绝未登记的字段和无法无损传到 INI 的路径。
    let mut options = serde_json::to_value(Options::default())?;
    for invalid in [
        json!({"overtone":{"language":"auto","developer":false,"link":true}}),
        json!({"overtone":{"language":"xx","developer":true}}),
        json!({"dx12":{"hunting":3}}),
        json!({"zzmidx12":{"input":"false"}}),
        json!({"wwmi-dx12":{"logging":true,"performance":false,"format":"png","effects":"/a\n[ADDON]","textures":"","screenshots":"","preset":""}}),
    ] {
        options["tools"] = json!({"game":invalid});
        assert!(Options::recovery_parse(&options.to_string()).is_err());
        // 验证正式请求入口，不能只依赖从数据库读取时发现问题。
        let body = serde_json::to_vec(&json!({"importer":"a","settings":options}))?;
        assert!(requested_change(&["save".into()], body.as_slice()).is_err());
    }
    Ok(())
}
