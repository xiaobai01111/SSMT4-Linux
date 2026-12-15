//! 真实 Git 来源和临时 HOME 覆盖纯数据复制、SQLite 登记及图像读取。

use super::{App, save, success};
use rusqlite::Connection;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io, path::Path};

const FOLDER: &str = "Game/Example Game";
const CONFIG: &str = r#"version = 7
type = "game"
id = "example-game"
game = "示例游戏"
default_channel = "cn"
default_quality = "HD"
[channels.cn]
name = "官服"
[entrypoints]
catalog = "manifests/index.json"
icon = "icon.png"
background = "bg.png"
script = "scripts/never.py"
"#;
// 图像的实际字节用来验证角色关联；PNG 签名也与桌面宿主的识别一致。
const ICON: &[u8] = b"\x89PNG\r\n\x1a\nicon";
const BACKGROUND: &[u8] = b"\x89PNG\r\n\x1a\nbackground";

// 夹具使用发布器相同的文件摘要格式，无需真实网络或玩家安装。
fn entry(name: &str, bytes: &[u8]) -> Value {
    let hash: String = Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect();
    json!({"path":name,"sha256":hash,"size":bytes.len()})
}

// 创建不可变的 Git 提交；损坏版只篡改摘要，让网络来源本身仍可正常读取。
pub(super) fn seed(app: &App, broken: bool) -> io::Result<String> {
    seed_config(app, broken, CONFIG)
}

fn seed_config(app: &App, broken: bool, config: &str) -> io::Result<String> {
    let path = app.repo.path().join(FOLDER);
    fs::create_dir_all(path.join("manifests"))?;
    let values = [
        ("sources.toml", config.as_bytes()),
        ("icon.png", ICON),
        ("bg.png", BACKGROUND),
        ("manifests/index.json", br#"{"schema":2,"type":"game-install","gameId":"example-game","releases":[]}"#.as_slice()),
    ];
    let mut files = Vec::new();
    for (name, bytes) in values {
        save(&path.join(name), bytes)?;
        files.push(entry(name, bytes));
    }
    // 即使描述符列入一个仓库中不存在的脚本，同步也应跳过而非尝试读取。
    files.push(entry("scripts/never.py", b"raise AssertionError"));
    if broken {
        files[2]["sha256"] = "0".repeat(64).into();
    }
    let manifest = json!({"schema":1,"type":"game","id":"example-game","files": files});
    save(&path.join("manifests/package.json"), serde_json::to_vec(&manifest)?)?;
    app.git(&["add", "--", "Game"])?;
    app.record_snapshot()
}

// 通过 GUI 使用的原生命令分别查询离线快照和游戏库。
fn resource(app: &App, action: &str) -> io::Result<Value> {
    let output = app.command().args(["resource-update", action]).output()?;
    Ok(serde_json::from_slice(&success(output)?)?)
}

// 直接查询 SQLite 排除从当前目录临时拼装列表也能假通过的情况。
fn database_count(home: &Path) -> io::Result<i64> {
    let db = Connection::open(home.join(".SSMT4-Linux/config/ssmt4.sqlite3")).map_err(io::Error::other)?;
    let sql = "SELECT count(*) FROM game_resources WHERE id='example-game' AND icon='icon.png' AND background='bg.png'";
    let count = db.query_row(sql, [], |row| row.get(0));
    count.map_err(io::Error::other)
}

#[test]
fn update_progress_counts_only_verified_resources() -> io::Result<()> {
    let app = App::new()?;
    // 同一个游戏先提交有效交付单，再提交损坏摘要；两轮都使用实际的发布命令。
    for broken in [false, true] {
        let commit = seed(&app, broken)?;
        let run = app.update(&commit).env("SSMT4_RESOURCE_PROGRESS", "1").output()?;
        let events: Vec<Value> = serde_json::Deserializer::from_slice(&run.stdout).into_iter().collect::<Result<_, _>>()?;
        assert_eq!(run.status.success(), !broken);
        assert_eq!(events[0], json!({"current":"resource"}));
        let manifests = events[1]["manifests"].as_u64().expect("清单项数");
        // 完成事件携带 finished 字段；整体提交回执不计入清单或游戏的完成项。
        let finished = events.iter().filter(|event| event.as_object().is_some_and(|fields| fields.contains_key("finished"))).count() as u64;
        assert_eq!(finished, manifests + u64::from(!broken));
        // 出错项只能出现开始事件，既不发完成事件，也不发整批成功回执。
        let end = events.last().expect("游戏回执");
        if broken {
            assert_eq!(end, &json!({"current":FOLDER}));
        } else {
            assert_eq!(events[events.len() - 2], json!({"finished":FOLDER,"version":null}));
            assert_eq!(end["commit"], commit);
        }
    }
    Ok(())
}

#[test]
fn displays_pinned_game_versions_independently_of_the_root_index() -> io::Result<()> {
    let app = App::new()?;
    let ledger = app.status()?;
    // 游戏按交付摘要同步：即使统一基线低于旧展示版本，也必须交付并刷新登记。
    for version in [json!(1), json!("1.0.3"), json!("1.0.0"), json!("1.0.1")] {
        let config = CONFIG.replace("version = 7", &format!("version = {version}"));
        let commit = seed_config(&app, false, &config)?;
        let offer = app.check()?;
        assert_eq!(offer["remote"][FOLDER], version);
        assert_eq!(offer["games"]["Example Game"], true);
        success(app.update(&commit).output()?)?;
        assert_eq!(resource(&app, "desktop-status")?["localGames"]["Example Game"], version);
        assert_eq!(app.check()?["available"], false);
        assert_eq!(app.status()?, ledger);
    }
    // 仓库仅替换配置而未重建摘要时，拒绝展示未经该交付单确认的版本。
    save(&app.repo.path().join(FOLDER).join("sources.toml"), CONFIG)?;
    app.git(&["add", "--", "Game"])?;
    app.record_snapshot()?;
    assert!(app.check().unwrap_err().to_string().contains("SHA-256"));
    Ok(())
}

#[test]
fn desktop_status_lists_only_registered_game_versions() -> io::Result<()> {
    let app = App::new()?;
    let commit = seed(&app, false)?;
    // 同一游戏只在远程仓库中出现时，不属于本机资源清单。
    assert_eq!(resource(&app, "desktop-status")?["localGames"], json!({}));
    success(app.update(&commit).output()?)?;
    // 键是交付目录而非游戏 ID，值来自配置而非总索引。
    assert_eq!(resource(&app, "desktop-status")?["localGames"], json!({"Example Game": 7}));
    Ok(())
}

// 使用真实助手的私有票据输入，固定提交来自隔离 Git 仓库，失效时不能访问网络。
fn desktop(app: &App, action: &str, ticket: &str) -> io::Result<Value> {
    use std::{io::Write, process::Stdio};
    let mut child = app.command().args(["resource-update", action]).stdin(Stdio::piped()).spawn()?;
    child.stdin.take().unwrap().write_all(ticket.as_bytes())?;
    super::receipt(child.wait_with_output())
}

#[test]
fn desktop_ticket_tracks_game_contents_when_all_versions_stay_equal() -> io::Result<()> {
    let app = App::new()?;
    let old = seed(&app, false)?;
    app.apply(&old)?;
    // 两个提交都使用版本 7，交付摘要不同，普通清单一个也没有变。
    let next = seed_config(&app, false, &CONFIG.replace("示例游戏", "新名称"))?;
    let mut preview = app.check()?;
    let status = resource(&app, "desktop-status")?;
    preview["origin"] = status["sources"][0]["key"].clone();
    assert_eq!(preview["remote"][FOLDER], 7);
    assert_eq!(preview["statuses"][FOLDER], "pending");
    let saved = desktop(&app, "desktop-read", &preview.to_string())?;
    assert_eq!(saved["value"]["localGames"]["Example Game"], 7);
    assert_eq!(saved["value"]["preview"]["available"], true);
    assert!(saved["value"]["preview"]["gameStamp"].is_null());
    let ticket = saved["ticket"].as_str().unwrap();
    // 另一入口已完成发布，读取和更新都应丢弃旧预览，不能重新提交旧操作。
    app.apply(&next)?;
    for action in ["desktop-read", "desktop-apply"] {
        let reply = desktop(&app, action, ticket)?;
        assert_eq!(reply["value"]["localGames"]["Example Game"], 7);
        assert!(reply["value"]["preview"].is_null());
        assert!(reply["value"]["selected"].is_null());
        assert_eq!(reply["ticket"], "null");
        if action == "desktop-apply" {
            assert_eq!(reply["value"]["errorCode"], "RESOURCE_CHECK_REQUIRED");
        }
    }
    let fresh = app.check()?;
    assert_eq!(fresh["statuses"][FOLDER], "synced");
    assert_eq!(fresh["available"], false);
    Ok(())
}

#[test]
fn updates_data_only_even_when_root_version_is_unchanged() -> io::Result<()> {
    let app = App::new()?;
    // 顶层资源版本不动，单个游戏交付单仍应触发更新提示。
    let commit = seed(&app, false)?;
    let offer = app.command().args(["resource-update", "check-local-git"]).arg(app.repo.path()).arg(&commit).output()?;
    let offer: Value = serde_json::from_slice(&success(offer)?)?;
    assert_eq!(offer["games"]["Example Game"], true);
    assert_eq!(offer["available"], true);
    success(app.update(&commit).output()?)?;
    assert!(!app.active(FOLDER).join("scripts").exists());
    assert_eq!(database_count(app.home.path())?, 1);
    let list = resource(&app, "games")?;
    assert_eq!(list[0]["name"], "示例游戏");
    assert_eq!(list[0]["channels"], json!(["cn"]));
    // 图标和背景必须根据同一游戏 ID 的不同角色分派。
    for (role, bytes) in [("icon", ICON), ("background", BACKGROUND)] {
        let image = app.command().args(["resource-update", "game-art", "example-game", role]).output()?;
        assert_eq!(success(image)?, bytes);
    }
    // 重复应用不复制、不重复注册；失败的候选不会替换原来的活动图像。
    let again: Value = serde_json::from_slice(&success(app.update(&commit).output()?)?)?;
    assert_eq!(again["changed"], false);
    let bad = seed(&app, true)?;
    assert!(!app.update(&bad).output()?.status.success());
    let retained = fs::read(app.active(FOLDER).join("bg.png"))?;
    assert_eq!(retained, BACKGROUND);
    assert_eq!(resource(&app, "games")?, list);
    // 删除临时安装目录后，下一次扫描应移除陈旧游戏登记。
    fs::remove_dir_all(app.active(FOLDER))?;
    assert_eq!(resource(&app, "games")?, json!([]));
    assert_eq!(database_count(app.home.path())?, 0);
    Ok(())
}

/// 纯本地包只需声明自己的数据入口，可以没有渠道与发布项。
#[test]
fn registers_manual_packages_and_ignores_local_scripts() -> io::Result<()> {
    let app = App::new()?;
    app.status()?;
    let folder = app.active("Game/Local");
    fs::create_dir_all(folder.join("art"))?;
    fs::create_dir_all(folder.join("manifests"))?;
    let config = "type='game'\nid='local'\nname='Local'\nversion=1\n[entrypoints]\ncatalog='manifests/index.json'\nicon='art/i.png'\nbackground='art/b.png'\nscript='run.sh'\n";
    save(&folder.join("sources.toml"), config)?;
    save(&folder.join("art/i.png"), ICON)?;
    save(&folder.join("art/b.png"), BACKGROUND)?;
    save(&folder.join("manifests/index.json"), br#"{"schema":2,"type":"game-install","gameId":"local","releases":[]}"#)?;
    // 文件已存在也不执行。即便它有独立的配置入口，本机登记仍来自 TOML 和图像。
    save(&folder.join("run.sh"), b"this is not an executable resource")?;
    // 按桌面的启动顺序先登记，可在打开游戏库或检查远程前看到手动安装的目录。
    success(app.command().arg("storage-bootstrap").output()?)?;
    assert_eq!(resource(&app, "desktop-status")?["localGames"], json!({"Local": 1}));
    let found = resource(&app, "games")?;
    assert_eq!(found[0]["id"], "local");
    assert_eq!(found[0]["channels"], json!([]));
    // 路径保留登记中的子目录，不能只使用图像文件名。
    assert_eq!(found[0]["iconPath"], json!(folder.join("art/i.png")));
    assert_eq!(found[0]["backgroundPath"], json!(folder.join("art/b.png")));
    let art = app.command().args(["resource-update", "game-art", "local", "icon"]).output()?;
    assert_eq!(success(art)?, ICON);
    // 一张图被替换时更新展示修订值，保持同一稳定游戏标识。
    save(&folder.join("art/b.png"), ICON)?;
    let updated = resource(&app, "games")?;
    assert_eq!(updated.as_array().map(Vec::len), Some(1));
    assert_ne!(updated[0]["revision"], found[0]["revision"]);
    // 背景入口可省略；未声明的旧图仍在目录中也不能被选作背景。
    save(&folder.join("sources.toml"), config.replace("background='art/b.png'\n", ""))?;
    let plain = resource(&app, "games")?;
    assert_eq!(plain[0]["id"], "local");
    assert_eq!(plain[0]["background"], "");
    assert_eq!(plain[0]["backgroundPath"], "");
    Ok(())
}

// 设置目录和启动时切换目录分两步；分别查询能区分待迁移与实际生效的根。
#[test]
fn listed_media_follows_active_data_directory() -> io::Result<()> {
    let app = App::new()?;
    app.apply(&seed(&app, false)?)?;
    let original = resource(&app, "games")?;
    let destination = app.home.path().join("自定义 数据目录");
    fs::create_dir(&destination)?;
    success(app.command().args(["ui-storage", "set", "data"]).arg(&destination).output()?)?;
    // 迁移前仍返回原来的文件；生效后同一份登记使用新根，媒体内容修订值不变。
    assert_eq!(resource(&app, "games")?, original);
    let boot: Value = serde_json::from_slice(&success(app.command().arg("storage-bootstrap").output()?)?)?;
    assert_eq!(boot["active"]["data"], json!(destination));
    let folder = destination.join("resource").join(FOLDER);
    let moved = resource(&app, "games")?;
    assert_eq!(moved[0]["iconPath"], json!(folder.join("icon.png")));
    assert_eq!(moved[0]["backgroundPath"], json!(folder.join("bg.png")));
    assert_eq!(moved[0]["revision"], original[0]["revision"]);
    Ok(())
}
