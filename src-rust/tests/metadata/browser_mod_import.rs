//! 实际导入使用会话中的偏好，覆盖正常默认值、用户关闭、失去授权和损坏档案。
use super::{Home, LOOPBACK, Result, Session, browser_data::dispatch, browser_home, key, records, write_fixture};
use anyhow::Context;
use serde_json::{Value, json};
use std::{fs, path::Path};

const MOD: &str = "[TextureOverrideFixture]\nhash = 12345678\n";

fn setup(home: &Home) -> Result<(Value, std::path::PathBuf)> {
    let (game, task, root) = crate::install_evidence::mod_target(home)?;
    // 旧版游戏映射需要程序自带的签名发行记录。复制到临时安装目录，仍由真实助手验签。
    let path = "resource/3DMigoto";
    let bundled = home.0.path().join("bundle").join(path);
    fs::create_dir_all(&bundled)?;
    fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join(path).join("sources.toml"), bundled.join("sources.toml"))?;
    // 测试清单明确提供 DX11 与 DX12。只使用隔离 HOME 内注册的任务。
    let source = home.root().join(path);
    fs::create_dir_all(&source)?;
    let manifest = format!(
        r#"[[sources]]
id = "fixture"
name = "Test"
repo = "example/test"
game_id = "{game}"
[sources.dx12]
version = "v1.3.28"
argument = "-use-d3d12"
sha256 = "{}"
"#,
        "a".repeat(64)
    );
    write_fixture(source.join("sources.toml"), manifest)?;
    let path = home.0.path().join("Model");
    fs::create_dir(&path)?;
    write_fixture(path.join("Model.ini"), MOD)?;
    Ok((json!({"game":game, "task":task, "operation":{"kind":"import","path":path,"origin":LOOPBACK}}), root))
}

fn verify_import(home: &Home, (request, root): (&Value, &Path), enabled: bool) -> Result {
    let output = home.ok(&["ui-migoto", "mods"], Some(request))?;
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    assert_eq!(reply.as_array().map(Vec::len), Some(1));
    assert_eq!(reply[0]["enabled"], enabled);
    // 不只检查 UI 回执。发布后的真实路径和正文也必须与启用状态一致。
    let path = Path::new(reply[0]["relativePath"].as_str().context("缺少导入后的相对路径")?);
    let expected = if enabled { "Mod/DX11/Mods" } else { "Mod/DX12/Mods/.Mods" };
    assert_eq!(path.parent(), Some(Path::new(expected)));
    assert_eq!(fs::read_to_string(root.join(path).join("Model.ini"))?, MOD);
    Ok(())
}

#[test]
fn folder_import_uses_live_preferences_and_rejects_stale_sessions() -> Result {
    let home = browser_home()?;
    // 先建立空档案会话，再引导测试游戏库。实际授权以页面启动回执为准。
    let session = Session::normal(&home, LOOPBACK)?;
    let (mut request, root) = setup(&home)?;
    let id = session.hello["sessionId"].as_str().context("缺少浏览器握手标识")?;
    request["operation"]["session"] = json!(id);
    request["workspace"] = json!("dx11");
    let invoke = |body: &Value| home.run(&["ui-migoto", "mods"], Some(body));
    // 未完成启动时不能将未获授权误作未设置。首次握手后按产品默认值启用。
    assert!(!invoke(&request)?.status.success());
    assert!(!root.join("Mod").exists());
    let initial = records("fixture");
    session.verify_start(&initial)?;
    verify_import(&home, (&request, &root), true)?;
    // 通过和桌面相同的写入入口关闭自动启用，累积效果以实际落盘路径验证。
    let prefs = |edit| -> Result<Value> { Ok(dispatch(&session, "mod-preferences", edit)?["value"].clone()) };
    let baseline = prefs(Value::Null)?;
    let off = prefs(json!({"expected":baseline,"patch":{"autoEnableOnImport":false}}))?;
    // 用户随后只改显示选项，不允许导入偏好再变为启用。
    let saved = prefs(json!({"expected":off,"patch":{"showModDetails":false}}))?;
    assert_eq!(saved["autoEnableOnImport"], false);
    request["workspace"] = json!("dx12");
    verify_import(&home, (&request, &root), false)?;
    // 退出后与新一轮握手后，旧请求均不再有导入权限。
    session.finish(Some(&initial))?;
    assert!(!invoke(&request)?.status.success());
    let next = Session::normal(&home, LOOPBACK)?;
    next.verify_start(&initial)?;
    assert!(!invoke(&request)?.status.success());
    // 新会话即便有旧的可信头，也不能用损坏文件或默认值完成导入。
    request["operation"]["session"] = next.hello["sessionId"].clone();
    let file = home.profile().join("SSMT4").join(format!("{}-mod-preferences.json", key(LOOPBACK)));
    let bytes = fs::read(&file)?;
    write_fixture(&file, b"{")?;
    assert!(!invoke(&request)?.status.success());
    assert_eq!(fs::read_dir(root.join("Mod/DX12/Mods/.Mods"))?.count(), 1);
    write_fixture(&file, bytes)?;
    next.finish(Some(&initial))
}
