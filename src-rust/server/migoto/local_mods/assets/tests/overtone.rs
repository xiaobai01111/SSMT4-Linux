//! 原生库走真实 ui-migoto 入口，所有配置和导入源只存在于隔离的临时任务。

use super::*;
use std::io::Write;

// 使用大于 JavaScript 安全整数的任务，保证端到端保持文本身份。
const MODS: &str = "mods";
const ROOT_PATH: &str = "Mod/DX12/Overtone/Library/Example Game";
const ID: &str = "9007199254740993";
const MANIFEST: &str = "format = 82\nid = 'test-id'\nname = 'Coat'\nobject = 'test'";

fn prepare() -> anyhow::Result<PathBuf> {
    let data = UserDirs::current()?.data_dir();
    // 复用实际安装回执校验，单有目录不授予写权限。
    let db = database(&data)?;
    let task = data.join("Game").join(ID);
    managed(&db, &task, "Body")?;
    // 选用测试库名以阻止后端把真实游戏名或组件路径硬编码进协议。
    let mapping = include_str!("../../../../../tests/fixtures/overtone.toml");
    let source = format!("[[sources]]\nid='demo'\nname='Example'\ngame_id='zenless'\nrepo='example/demo'\n{mapping}");
    fixture(&data, "resource/3DMigoto/sources.toml", &source)?;
    Ok(task)
}

fn payload(operation: Value) -> Value {
    json!({"game":"zenless","task":ID,"workspace":"overtone","operation":operation})
}

fn list_native() -> anyhow::Result<Value> {
    reply(MODS, payload(json!({"kind":"list"})))
}

// 与页面相同，后续动作携带刚才看到的库版本。
fn change(view: &Value, mut operation: Value) -> anyhow::Result<Value> {
    operation["revision"] = view["revision"].clone();
    reply(MODS, payload(operation))
}

#[test]
fn native_does_not_mutate_wwmi_or_stale_selections() -> anyhow::Result<()> {
    isolated("overtone::native_does_not_mutate_wwmi_or_stale_selections", || {
        let task = prepare()?;
        let root = task.join(ROOT_PATH);
        // 首次查看既不生成搭配文件，也不创建原生目录。
        assert_eq!(list_native()?["entries"], json!([]));
        assert!(!root.exists());
        fixture(&task, "Mod/DX12/Mods/Keep/a.ini", MOD_INI)?;
        fixture(&root, "character/test/coat/overtone.mod.toml", MANIFEST)?;
        let profile = "# player\nversion = 2\nserial = 17\n[drawn]\nselected = [{ id='test-id', was='old', pieces=['part'] }]\n";
        fixture(&root, "overtone.profile.toml", profile)?;
        let first = list_native()?;
        assert_eq!(first["entries"][0]["enabled"], true);
        let saved = change(&first, json!({"kind":"save","name":"A.B"}))?;
        let disable = json!({"kind":"toggle","id":"test-id","enabled":false});
        // 旧页面不能把刚写入的搭配覆盖掉。启停时包本身留在原位置。
        assert!(change(&first, disable.clone()).is_err());
        let off = change(&saved, disable)?;
        assert_eq!(off["entries"][0]["enabled"], false);
        let on = change(&off, json!({"kind":"apply","name":"A.B"}))?;
        assert_eq!(on["current"], "A.B");
        // 用独立解析器复核写回去的选项和序号，不能只断言页面状态。
        let text = fs::read_to_string(root.join("overtone.profile.toml"))?;
        assert!(text.contains("# player"));
        let doc: toml::Table = toml::from_str(&text)?;
        assert_eq!(doc["serial"].as_integer(), Some(20));
        assert_eq!(doc["drawn"]["selected"][0]["pieces"][0].as_str(), Some("part"));
        let deleted = change(&on, json!({"kind":"delete","name":"A.B"}))?;
        assert_eq!(deleted["presets"], json!([]));
        assert!(deleted["current"].is_null());
        assert_eq!(fs::read_to_string(task.join("Mod/DX12/Mods/Keep/a.ini"))?, MOD_INI);
        assert!(root.join("character/test/coat/overtone.mod.toml").exists());
        Ok(())
    })
}

#[test]
fn native_import_checks_identity_and_keeps_original() -> anyhow::Result<()> {
    isolated("overtone::native_import_checks_identity_and_keeps_original", || {
        let task = prepare()?;
        let src = tempfile::tempdir()?;
        fixture(src.path(), "Model/overtone.mod.toml", MANIFEST)?;
        let import = payload(json!({"kind":"import","path":src.path().join("Model")}));
        // 选取本地目录之后游戏可能重装，旧任务必须失效。
        let mut stale = import.clone();
        stale["task"] = json!("42");
        assert!(call_assets(MODS, stale).is_err());
        let first = reply(MODS, import.clone())?;
        assert_eq!(first["entries"][0]["relativePath"], "Model");
        assert!(call_assets(MODS, import).is_err());
        let on = change(&first, json!({"kind":"toggle","enabled":true,"id":"test-id"}))?;
        let remove = json!({"kind":"remove","id":"test-id"});
        assert!(change(&on, remove.clone()).is_err());
        let off = change(&on, json!({"kind":"toggle","enabled":false,"id":"test-id"}))?;
        assert_eq!(change(&off, remove)?["entries"], json!([]));
        assert!(src.path().join("Model/overtone.mod.toml").is_file());
        // 可恢复移除不永久删除内容。WWMI 的目录在整条路径上都不应创建。
        assert!(task.join("Mod/DX12/Overtone/Removed").is_dir());
        assert!(!task.join(DX12).exists());
        Ok(())
    })
}

#[test]
fn native_archive_and_profile_boundaries() -> anyhow::Result<()> {
    isolated("overtone::native_archive_and_profile_boundaries", || {
        let task = prepare()?;
        let root = task.join(ROOT_PATH);
        let src = tempfile::tempdir()?;
        let file = src.path().join("Mod.zip");
        // 真实 ZIP 按单层包装目录导入，不借助 INI 包标记。
        let mut zip = zip::ZipWriter::new(File::create_new(&file)?);
        zip.start_file("Wrapped/overtone.mod.toml", zip::write::SimpleFileOptions::default())?;
        zip.write_all(MANIFEST.as_bytes())?;
        drop(zip.finish()?);
        let view = reply(MODS, payload(json!({"kind":"import-archive","path":file})))?;
        assert_eq!(view["entries"][0]["id"], "test-id");
        // 绝不能将运行库未来格式重置为空表，也不能借符号链接改动库外文件。
        fixture(&root, "overtone.profile.toml", "version=99")?;
        assert!(list_native().is_err());
        assert_eq!(fs::read_to_string(root.join("overtone.profile.toml"))?, "version=99");
        // 即使损坏文件由链接代替，也不得读取链接目标。
        remove_fixture(&root.join("overtone.profile.toml"))?;
        link(&file, &root.join("overtone.profile.toml"))?;
        assert!(list_native().is_err());
        Ok(())
    })
}
