//! 覆盖共享开关、导入器选项和安装任务三个独立的持久化范围。

mod adapters;
mod tool_settings;

use super::sources::parse_importers;
use super::{Change, Options, configured_game, database, for_check, importers, requested_change, save, snapshot};
use anyhow::Context;
use serde_json::json;
use std::fs;

#[test]
fn migoto_undeploy_requires_reachable_data_even_when_no_task_directory_is_visible() -> anyhow::Result<()> {
    let volume = tempfile::tempdir()?;
    // 已打开的根缺少任务目录时可以撤销；整个卷缺失则不能确认清理结果。
    super::deployment::undeploy(volume.path(), "41")?;
    let missing = volume.path().join("unmounted");
    assert_eq!(super::deployment::status_root(&missing).unwrap_err().kind(), std::io::ErrorKind::NotFound);
    assert!(super::deployment::undeploy(&missing, "41").is_err());
    assert!(!missing.exists());
    Ok(())
}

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

const PROJECT_BUNNY: &str = r#"
    [sources.dx12]
    version = "v1.3.28"
    argument = "-use-d3d12"
    sha256 = "9f76b68a869246cd40b506d91acfc8ca7ead2dbce10239e3406f9eb5da94c9ad"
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
    let written = fs::write(dir.join("sources.toml"), format!("{SOURCES}{PROJECT_BUNNY}"));
    written.context("写入测试来源清单")?;
    let mapped = importers(root.path())?;
    assert_eq!(mapped.len(), 2);
    let stored = |id: &str, delay| Change::Importer { importer: id.into(), settings: Options { delay, ..Options::default() } };
    // 关闭启动不阻止保存；覆盖一个导入器不能影响另一个。
    save(db, &mapped, stored("a", 10))?;
    let library = root.path().join("ProjectBunny/d3d12.dll");
    let settings = Options { delay: 20, dx12_library: Some(library.to_string_lossy().into_owned()), ..Options::default() };
    save(db, &mapped, Change::Importer { importer: "b".into(), settings })?;
    save(db, &mapped, stored("a", 30))?;
    assert!(save(db, &mapped, stored("library", 40)).is_err());
    assert!(disabled("game-a")?.is_none());
    // 检查不受全局门控，且只从活动映射读取保存到对应导入器的文件。
    let (checked, settings) = for_check((db, "game-b"), root.path())?.context("检查未读取已登记导入器")?;
    assert_eq!(settings.dx12_library.as_deref(), library.to_str());
    assert!(for_check((db, "unknown-game"), root.path())?.is_none());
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
    // 旧清单保留已保存选项及 DX12 声明，不为缺失的 DX11 参数猜测默认值。
    let dx11 = uninstalled.get("dx11");
    assert!(checked.dx11.is_none() && dx11.is_none());
    assert_eq!(uninstalled["gameName"], "测试游戏");
    let task = uninstalled.get("taskId");
    assert!(task.is_none());
    assert_eq!(uninstalled["options"]["delay"], 20);
    assert_eq!(uninstalled["options"]["dx12Library"], json!(library));
    assert_eq!(uninstalled["dx12"], serde_json::to_value(checked.dx12)?);
    assert_eq!(uninstalled["dx12"]["importer"], "projectbunny");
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
fn migoto_projects_each_declared_dx11_argument_independently_of_dx12() -> anyhow::Result<()> {
    // 主仓测试不要求另行检出资源仓库。用同一份清单覆盖已有开关和新游戏。
    let declarations = [
        ("wwmi", "-dx11"),
        ("zzmi", "-use-d3d11"),
        ("efmi", "-force-d3d11"),
        ("gimi", "-force-d3d11"),
        ("srmi", "-force-d3d11"),
        ("himi", "-force-d3d11"),
        ("sample-mi", "-sample-d3d11"),
    ];
    let mut manifest = String::new();
    for (id, flag) in declarations {
        manifest.push_str(&format!(
            "[[sources]]\nid='{id}'\nname='{id}'\nrepo='example/{id}'\ngame_id='game-{id}'\n[sources.dx11]\nargument='{flag}'\n"
        ));
    }
    // 最后一个游戏同时声明两种参数，切换 DX11 开关不能覆盖另一种模式。
    manifest.push_str(PROJECT_BUNNY);
    let mapped = parse_importers(manifest.as_bytes())?;
    assert_eq!(mapped.len(), declarations.len());
    for (source, (id, flag)) in mapped.iter().zip(declarations) {
        assert_eq!(source.id, id);
        assert_eq!(serde_json::to_value(&source.dx11)?, json!({"argument":flag}));
    }
    let changed = manifest.replace("-sample-d3d11", "-other-renderer");
    let updated = parse_importers(changed.as_bytes())?.pop().context("缺少自定义导入器")?;
    assert_eq!(updated.id, "sample-mi");
    assert_eq!(serde_json::to_value(updated.dx11)?, json!({"argument":"-other-renderer"}));
    assert_eq!(serde_json::to_value(updated.dx12)?["argument"], "-use-d3d12");
    Ok(())
}

#[test]
fn migoto_rejects_malformed_dx11_declarations_and_non_game_sources() {
    let manifest = |argument: &str| format!("{SOURCES}\n[sources.dx11]\nargument = {}", json!(argument));
    // 限长包括第一个连字符。空白、控制字符和命令片段不能被裁剪后重新解释。
    assert!(parse_importers(manifest(&format!("-{}", "a".repeat(63))).as_bytes()).is_ok());
    let malformed = ["", "-", "dx11", "--dx11", "-1", "-游戏", " -a", "-a ", "-a -b", "-a\tb", "-a\n", "-a\0"];
    let fragments = ["-a/b", "-a\\b", "-a\"b", "-a'b", "%command%", "-a%command%", "-a;run", "-a=1"];
    let too_long = format!("-{}", "a".repeat(64));
    for value in malformed.into_iter().chain(fragments).chain([too_long.as_str()]) {
        let error = parse_importers(manifest(value).as_bytes()).unwrap_err();
        assert!(error.to_string().contains("DX11"), "{value:?}: {error}");
    }
    // 显式表必须只有 argument，不能混入安装权限或把独立包改为直启来源。
    let valid = manifest("-custom");
    for invalid in [
        format!("{SOURCES}\n[sources.dx11]"),
        format!("{SOURCES}\ndx11 = ['-one']"),
        format!("{SOURCES}\n[sources.dx11]\nargument = 1"),
        format!("{valid}\nversion = 'v1.0.0'"),
        valid.replace("game_id = \"game-b\"", ""),
        valid.replace("id = \"b\"", "id = \"xxmi-libs\""),
        valid.replace("id = \"b\"", "id = \"zzmidx12\"\n    provider = \"github_releases\""),
    ] {
        assert!(parse_importers(invalid.as_bytes()).is_err(), "{invalid}");
    }
}

#[test]
fn dx11_ini_policy_is_explicit_and_independent_of_renderer_arguments() -> anyhow::Result<()> {
    // 用同一个新导入器切换策略，缺少直启参数的发行方入口也可独立声明。
    let base = SOURCES.replace("id = \"b\"", "id = \"sample-mi\"");
    for (field, expected) in [("", false), ("optimize_dx11_ini = false", false), ("optimize_dx11_ini = true", true)] {
        let manifest = format!("{base}\n{field}\n");
        let mapped = parse_importers(manifest.as_bytes())?;
        let [other, sample] = mapped.as_slice() else { anyhow::bail!("应保留两项游戏绑定") };
        assert!(!other.optimize_dx11_ini);
        assert_eq!(sample.id, "sample-mi");
        assert!(sample.dx11.is_none());
        assert_eq!(sample.optimize_dx11_ini, expected);
        // 设置快照只读投影有效布尔值，不混入用户选项。
        assert_eq!(serde_json::to_value(sample)?["optimizeDx11Ini"], expected);
        let both = format!("{manifest}[sources.dx11]\nargument = '-sample-d3d11'\n{PROJECT_BUNNY}");
        let projected = parse_importers(both.as_bytes())?.pop().context("缺少双模式导入器")?;
        assert_eq!(projected.optimize_dx11_ini, expected);
        // 普通直启与 Mod 的参数来自同一份声明，不为没有适配器的游戏猜测参数。
        use super::MigotoMode;
        assert_eq!(projected.renderer_argument(MigotoMode::try_from("dx11".to_owned()).unwrap()), Some("-sample-d3d11"));
        assert_eq!(projected.renderer_argument(MigotoMode::try_from("dx12".to_owned()).unwrap()), Some("-use-d3d12"));
        assert_eq!(projected.renderer_argument(MigotoMode::try_from("zzmidx12".to_owned()).unwrap()), None);
        assert_eq!(sample.renderer_argument(MigotoMode::try_from("dx11".to_owned()).unwrap()), None);
        assert_eq!(serde_json::to_value(projected.dx11)?["argument"], "-sample-d3d11");
        assert_eq!(serde_json::to_value(projected.dx12)?["argument"], "-use-d3d12");
    }
    Ok(())
}

#[test]
fn dx11_ini_policy_rejects_non_booleans_and_non_game_sources() {
    // 声明错误不能按缺省值继续使用，也不能藏在直启参数表中。
    for value in ["'true'", "'false'", "1", "0", "[]", "{}"] {
        let invalid = format!("{SOURCES}\noptimize_dx11_ini = {value}");
        let error = parse_importers(invalid.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("optimize_dx11_ini"), "{value}: {error}");
    }
    let nested = format!("{SOURCES}\n[sources.dx11]\nargument = '-custom'\noptimize_dx11_ini = true");
    assert!(parse_importers(nested.as_bytes()).is_err());
    // 独立包和公共库连 false 也不能声明，误给公共库加上游戏绑定也不能获得权限。
    for id in ["xxmi-libs", "zzmidx12", "package"] {
        let source = format!("[[sources]]\nid='{id}'\nname='Library'\nrepo='example/pkg'\noptimize_dx11_ini=false");
        let error = parse_importers(source.as_bytes()).unwrap_err();
        assert!(error.to_string().contains("optimize_dx11_ini"), "{error}");
    }
    let library = SOURCES.replace("id = \"b\"", "id = \"xxmi-libs\"");
    assert!(parse_importers(format!("{library}\noptimize_dx11_ini = true").as_bytes()).is_err());
}

#[test]
fn migoto_rejects_unsafe_or_unpinned_dx12_metadata() {
    // 任一错误都拒绝整份固定映射，不能退回成可启动但未经校验的后端。
    for invalid in [
        PROJECT_BUNNY.replace("-use-d3d12", "-use-d3d12 -other"),
        PROJECT_BUNNY.replace("v1.3.28", "latest"),
        PROJECT_BUNNY.replace("9f76b68a", "unhashed"),
        format!("{PROJECT_BUNNY}\nurl = 'https://example.invalid/d3d12.dll'"),
        format!("{PROJECT_BUNNY}\nimporter = 'wwmi-dx12'"),
        format!("{PROJECT_BUNNY}\nimporter = 'zzmidx12'"),
    ] {
        assert!(parse_importers(format!("{SOURCES}{invalid}").as_bytes()).is_err(), "{invalid}");
    }
    let library = SOURCES.replace("[[sources]]\n    id = \"a\"", &format!("{PROJECT_BUNNY}\n    [[sources]]\n    id = \"a\""));
    assert!(parse_importers(library.as_bytes()).is_err());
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
    for invalid in [json!(null), json!(""), json!("d3d12.dll"), json!("/folder\0/d3d12.dll")] {
        options["dx12Library"] = invalid;
        assert!(save_request(json!({"importer": "a", "settings": options})).is_err());
    }
    options["dx12Library"] = json!("/offline/ProjectBunny/d3d12.dll");
    // 保存允许磁盘离线；实际文件与固定 SHA-256 交给预检和启动验证。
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

#[test]
fn game_can_select_only_proxy_or_explicitly_disable_loaders() -> anyhow::Result<()> {
    let fixture = |loaders: &str| format!("{SOURCES}loaders = {loaders}\n{PROJECT_BUNNY}");
    let modes = |list: &str| -> anyhow::Result<Vec<String>> {
        let mappings = parse_importers(fixture(list).as_bytes())?;
        let selected = mappings.last().context("缺少游戏声明")?;
        Ok(selected.capabilities().iter().map(|row| row.mode.folder().to_owned()).collect())
    };
    // 旧游戏省略列表时仍列出所有可用协议，显式空列表应禁止该游戏的任何加载器。
    assert_eq!(modes(r#"["dx12"]"#)?, ["dx12"]);
    assert!(modes("[]")?.is_empty());
    assert!(modes(r#"["dx12","dx12"]"#).is_err());
    assert!(modes(r#"["missing"]"#).is_err());
    Ok(())
}
