//! 验证声明可以独立增加变量和渲染策略，也覆盖旧档案最容易被手工环境覆盖的边界。
//! 测试传入环境快照，避免读取或修改真实游戏进程的环境。
use super::*;
use crate::server::game_launch::runtime::config;

// 使用全新的组件、工作区、环境变量和命令行开关，防止实现只认现有名称。
fn fixture() -> Value {
    json!({
        "version":1, "nativeFields":["mode"],
        "arguments":{"FIXTURE_GAME":"game"},
        "installer":{"launcher":"fixture-tool","component":"fixture","prefix":"TEST_PREFIX","tool":"TEST_TOOL","unset":[],"values":{}},
        "authority":{"prefix":"TEST_PREFIX","tool":"TEST_TOOL","verb":"TEST_ACTION","argument":"start",
            "keys":["TEST_RESERVED"],"namespaces":["CONTROL_"],"snapshot":["TEST_TOOL"]},
        "bridge":{"overrides":"TEST_RULES","legacy":"TEST_FALLBACK","addon":"TEST_ADDON","library":"TEST_LIB",
            "install":"CONTROL_INSTALL","read":"TEST_READ","write":"TEST_WRITE"},
        // 日志开关与采集目标也来自同一个临时资源目录。
        "diagnostics":{"debug":"TEST_DEBUG","category":"test","channels":[],"rules":[],
            "redirect":{"switch":"TEST_LOG","identity":"TEST_RESERVED","directory":"TEST_OUT",
                "prefix":"run-","fallback":"sample","filePrefix":"sample-","files":[]}},
        "graphics":{
            "layout":{"roots":["app"],"shared":"lib","base":"runtime",
                "x64":{"lib":"lib64","aliases":["wide"]},"x86":{"lib":"lib32","aliases":["small"]}},
            "components":[{"id":"sample","placeholder":"SAMPLE_DIR","label":"Sample","prefer":"enabled",
                "libraries":{"folder":"sample","required":["sample.dll"],"optional":[]},"when":[{"path":"/enabled","is":true}]}],
            "renderers":[{
                "graphicsApi":"demo","component":"sample","force":{"path":"/forced","argument":"-sample"},
                "requirements":{"direct":"missing direct","loader":"missing loader"},
                "overrides":[{"path":"/forced","value":false}]
            }],
            "conflicts":"sample|legacy"
        },
        "groups":[{"component":"sample","rules":[
            {"keys":["SAMPLE_FEATURE"],"value":{"type":"field","path":"/setting"}},
            {"keys":["SAMPLE_FEATURE"],"value":{"type":"text","text":"suffix"},"append":";"},
            {"keys":["SAMPLE_FLAG"],"value":{"type":"flag","any":[{"path":"/enabled","is":true}]}}
        ]}]
    })
}

fn template() -> Value {
    json!({"mode":"fixture","sample":{"version":"auto"},"enabled":true,"forced":true,"setting":"input"})
}

// 单元测试不修改全局快照。用可编辑的字段结构验证跨字段约束，文件格式另由读取入口测试。
fn declared_policy(source: Value) -> io::Result<Policy> {
    let policy = serde_json::from_value::<Policy>(source)?;
    policy.validate_with(&template(), &|id| id == "fixture")?;
    Ok(policy)
}

#[test]
fn new_field_and_render_stack_only_require_declarations() -> io::Result<()> {
    let policy = declared_policy(fixture())?;
    let mut runtime = template();
    let inputs = Inputs { runtime: &runtime, files: &Value::Null, target: &Value::Null, scope: Scope::default() };
    let mut env = Env::new();
    // 多条规则作用于同一个变量，收据中仍只登记一次，最终值保持资源声明的追加顺序。
    let receipt = policy.compose(&inputs, &mut env)?;
    assert_eq!(receipt["keys"], json!(["SAMPLE_FEATURE", "SAMPLE_FLAG"]));
    assert_eq!(env["SAMPLE_FEATURE"], "input;suffix");
    assert_eq!(env["SAMPLE_FLAG"], "1");
    let graphics = &policy.graphics;
    assert_eq!(graphics.component("SAMPLE_DIR", &runtime), Some("sample"));
    assert_eq!(graphics.forced(&runtime)?, Some("-sample"));
    // 参数匹配忽略大小写并允许显式赋值，但不能删掉带相同前缀的其他配置。
    assert!(graphics.conflicts("--LEGACY=1"));
    assert!(!graphics.conflicts("literal-legacy"));
    assert!(!graphics.conflicts("-legacy-runtime"));
    // 固定工作区只覆盖当次选择，不改变声明的默认开关。
    graphics.apply("demo", &mut runtime)?;
    assert_eq!(graphics.forced(&runtime)?, None);
    assert_eq!(template()["forced"], true);
    Ok(())
}

#[test]
fn disabled_component_blocks_arguments_and_both_entry_routes() -> io::Result<()> {
    let policy = declared_policy(fixture())?;
    let mut runtime = template();
    runtime["enabled"] = false.into();
    let mut env = Env::from([("SAMPLE_FEATURE".into(), "host".into())]);
    let inputs = Inputs { runtime: &runtime, files: &Value::Null, target: &Value::Null, scope: Scope::default() };
    // 关闭组件时不得写入它的任何变量，也不得使用其目录占位符或强制参数。
    policy.compose(&inputs, &mut env)?;
    assert_eq!(env["SAMPLE_FEATURE"], "host");
    assert!(!env.contains_key("SAMPLE_FLAG"));
    let graphics = &policy.graphics;
    assert_eq!(graphics.component("SAMPLE_DIR", &runtime), None);
    assert_eq!(graphics.forced(&runtime)?, None);
    // 同一缺失依赖经两个入口返回不同提示，旧工作区也不能回退到首条声明。
    assert_eq!(graphics.require("demo", &runtime, Route::Direct).unwrap_err().to_string(), "missing direct");
    assert_eq!(graphics.require("demo", &runtime, Route::Loader).unwrap_err().to_string(), "missing loader");
    assert!(graphics.require("gone", &runtime, Route::Direct).is_err());
    Ok(())
}

// 每次仅变更一个字段，保持其余部分有效，避免多个错误掩盖被检查的场景。
fn expect_rejected(pointer: &str, replacement: Value) {
    let mut doc = fixture();
    *doc.pointer_mut(pointer).unwrap() = replacement;
    assert!(declared_policy(doc).is_err(), "{pointer}");
}

#[test]
fn malformed_or_unsupported_operations_fail_as_a_unit() {
    // 在解码阶段验证未知字段、未知指令、重复键、缺少的组件或模板字段以及错误的字段类型。
    for (pointer, replacement) in [
        ("/version", json!(9)),
        ("/authority/tool", json!("PATH")),
        ("/authority/verb", json!("TEST_TOOL")),
        ("/authority/argument", json!("start --extra")),
        ("/authority/namespaces", json!([""])),
        ("/authority/snapshot", json!(["SSMT4_TEST"])),
        ("/bridge/write", json!("TEST_READ")),
        ("/diagnostics/debug", json!("PATH")),
        ("/diagnostics/rules", json!([{"key":"TEST_LOG","library":"libX/invalid","fallback":"1"}])),
        ("/groups/0/rules/0/keys", json!(["TEST_PREFIX"])),
        ("/groups/0/component", json!("missing")),
        ("/nativeFields", json!(["gone"])),
        ("/groups/0/rules/0/value", json!({"type":"command","text":"example"})),
        ("/groups/0/rules/0/value", json!({"type":"text","text":"new","other":"ignored"})),
        ("/groups/0/rules/0/keys", json!(["SAMPLE", "SAMPLE"])),
        ("/groups/0/rules/0/value/path", json!("/gone")),
        ("/groups/0/rules/0/value/path", json!("/enabled")),
        ("/graphics/components/0/when/0/is", json!("true")),
        ("/graphics/renderers/0/force/argument", json!("-sample extra")),
        ("/graphics/conflicts", json!("[")),
        ("/graphics/renderers/0/overrides/0/path", json!("/setting")),
    ] {
        expect_rejected(pointer, replacement);
    }
}

#[test]
fn a_declaration_cannot_publish_host_controls() {
    // 已有清理操作可以删掉继承的路径。新声明不能直接替换加载路径或写入通信变量。
    for key in ["SSMT4_TEST", "ELECTRON_TEST", "LD_PRELOAD", "PATH", "SHELL", "HOME", "A=B", ""] {
        expect_rejected("/groups/0/rules/0/keys", json!([key]));
    }
}

#[test]
fn bundled_policy_preserves_user_overrides_and_inherited_choices() -> io::Result<()> {
    let profile = json!({
        "runtime":{"proton":{"language":"ja","disableSteamOverlay":true,"dllOverrides":"manual=n"},
            "dxvk":{"maxFps":0.2,"dlss":true},"vkd3d":{"dxr":"on"}},
        "launch":{"env":[{"key":"LANG","value":"one"},{"key":"LANG","value":""}]}
    });
    let config = config::normalize(&profile, &config::read(&profile)?)?;
    // 删除叠加层时其它预加载项仍按源顺序保留。用户指定的空串与缺失不同。
    let inherited = json!({"LD_PRELOAD":"/one:/tmp/gameoverlayrenderer.so /two","WINEDLLOVERRIDES":"host=n",
        "VKD3D_CONFIG":"dxr11 nodxr;keep","VKD3D_DEBUG":"","SSMT4_TEST":"host"});
    let result = build((&config, &Value::Null), (&json!({}), Scope::default()), serde_json::from_value(inherited)?)?;
    let env = &result["env"];
    // 档案同名变量最后一项优先，语言规则仍影响未被覆盖的区域设置。
    assert_eq!(env["LANG"], "");
    assert_eq!(env["LC_ALL"], "ja_JP.UTF-8");
    assert_eq!(env["LD_PRELOAD"], "/one:/two");
    assert_eq!(env["WINEDLLOVERRIDES"], "manual=n;gameoverlayrenderer,gameoverlayrenderer64=");
    assert_eq!(env["VKD3D_CONFIG"], "keep,dxr");
    assert_eq!(env["VKD3D_DEBUG"], "");
    assert_eq!(result["envProvenance"]["defaultVkd3dDebug"], false);
    // 仅打开 DLSS 也会请求 NVAPI。检查启用与禁用两个布尔变量恰好互补。
    assert_eq!(env["PROTON_ENABLE_NVAPI"], "1");
    assert_eq!(env["PROTON_DISABLE_NVAPI"], "0");
    assert_eq!(env["DXVK_CONFIG"], "dxvk.maxFrameRate=1;dxgi.maxFrameRate=1;d3d9.maxFrameRate=1;dxvk.enableNvCudaInterop=True");
    // 私有环境没有来源标记，且不允许随着手工配置进入游戏。
    let private = env.get("SSMT4_TEST");
    assert!(private.is_none());
    Ok(())
}

#[test]
fn inherited_runtime_identity_is_rebound_while_system_paths_are_preserved() -> io::Result<()> {
    let policy = declared_policy(fixture())?;
    let authority = &policy.authority;
    // 使用新的角色名和命名空间，确保宿主按资源声明识别本次要清理的旧身份。
    let mut env = Env::new();
    for key in ["TEST_TOOL", "TEST_PREFIX", "TEST_ACTION", "TEST_RESERVED", "CONTROL_OLD"] {
        assert!(authority.reserved(key));
        env.insert(key.to_owned(), "old".to_owned());
    }
    env.insert("PATH".into(), "/system".into());
    let files = json!({"proton":"/selected/tool","prefix":"/selected/prefix"});
    let runtime = json!({"mode":"proton","enabled":false});
    policy.compose(&Inputs { runtime: &runtime, files: &files, target: &Value::Null, scope: Scope::default() }, &mut env)?;
    // 工具和前缀只来自文件快照。普通继承路径仍有效，旧命名空间下的未知字段也必须消失。
    assert_eq!(env["PATH"], "/system");
    assert_eq!(env["TEST_TOOL"], "/selected/tool");
    assert_eq!(env["TEST_PREFIX"], "/selected/prefix");
    assert_eq!(env["TEST_ACTION"], "start");
    assert!(!env.contains_key("CONTROL_OLD"));
    assert!(!env.contains_key("TEST_RESERVED"));
    Ok(())
}

#[test]
fn user_entries_cannot_override_the_worker_or_host_environment() {
    // 保存和启动共用同一校验，不能以空值清除宿主通信变量或兼容层身份。
    for key in [
        "SSMT4_WORKTREE_RESOURCES",
        "ELECTRON_RUN_AS_NODE",
        "WINEPREFIX",
        "PROTONPATH",
        "PROTON_VERB",
        "GAMEID",
        "STORE",
        "EXE",
        "STEAM_COMPAT_DATA_PATH",
        "UMU_ID",
    ] {
        let profile = json!({"launch":{"env":[{"key":key,"value":""}]}});
        let result = config::read(&profile);
        assert_eq!(result.err().unwrap().kind(), io::ErrorKind::InvalidInput, "{key}");
    }
}

#[test]
fn explicit_game_environment_keeps_user_paths_unavailable_to_resource_rules() -> io::Result<()> {
    // 玩家主动设置游戏进程的路径仍然有效。资源不得将相同键改成自己的启动路径。
    for key in ["PATH", "SHELL", "HOME", "LD_PRELOAD", "LD_LIBRARY_PATH"] {
        let profile = json!({"launch":{"env":[{"key":key,"value":"/user/choice"}]}});
        let config = config::normalize(&profile, &config::read(&profile)?)?;
        let result = build((&config, &Value::Null), (&json!({}), Scope::default()), Env::new())?;
        assert_eq!(result["env"][key], "/user/choice");
        expect_rejected("/groups/0/rules/0/keys", json!([key]));
    }
    Ok(())
}

#[test]
fn graphics_resources_reject_ambiguous_or_external_entries() {
    // 目录、别名和恢复文件都来自同一份声明，不能把包外路径或应用入口当成 DLL。
    for (key, value) in [
        ("/layout/roots", json!(["../outside"])),
        ("/layout/x86/aliases", json!(["WIDE"])),
        ("/layout/x64/aliases", json!([])),
        ("/components/0/libraries/folder", json!("/outside")),
        ("/components/0/libraries/required", json!([])),
        ("/components/0/libraries/optional", json!(["SAMPLE.DLL"])),
        ("/components/0/libraries/required", json!(["start.exe"])),
    ] {
        let mut bad = fixture();
        *bad["graphics"].pointer_mut(key).expect("夹具路径") = value;
        assert!(declared_policy(bad).is_err(), "{key}");
    }
    // 不存在于清单中的文件即便后缀正确，也不得作为恢复候选项。
    let mut bad = fixture();
    bad["graphics"]["components"][0]["libraries"]["restore"] = json!({"sample.dll":"unlisted.dll"});
    assert!(declared_policy(bad).is_err());
}

#[test]
fn scoped_variables_require_the_current_game_and_an_active_loader() -> io::Result<()> {
    let mut source = fixture();
    let runtime = template();
    // 同一份环境声明用于不同的游戏、不同加载器和普通启动，不依赖任何实际游戏安装。
    source["groups"][0]["games"] = json!(["game-a", "game-b"]);
    source["groups"][0]["loaders"] = json!(["tool"]);
    let policy = declared_policy(source.clone())?;
    for (game, loader, active) in [
        ("game-a", Some("tool"), true),
        ("game-b", Some("tool"), true),
        ("game-c", Some("tool"), false),
        ("game-a", None, false),
        ("game-a", Some("other"), false),
    ] {
        let scope = Scope { game: Some(game), loader };
        let input = Inputs { runtime: &runtime, target: &Value::Null, files: &Value::Null, scope };
        let mut env = Env::new();
        policy.compose(&input, &mut env)?;
        assert_eq!(env.contains_key("SAMPLE_FEATURE"), active);
    }
    // 误写过滤条件不能让全局启动转而执行本来只属于一个组合的规则。
    for bad in [json!([]), json!(["id", "id"]), json!(["../outside"])] {
        source["groups"][0]["games"] = bad;
        assert!(declared_policy(source.clone()).is_err());
    }
    Ok(())
}
