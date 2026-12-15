//! 从输入和实际交付环境独立构造预期值，避免用启动摘要反推子进程收到了什么。
use super::super::super::{config, environment};
use super::{prepare, snapshot};
use serde_json::{Value, json};
use std::{collections::HashSet, fs, io, path::Path};

fn messages(events: &[Value]) -> Vec<&str> {
    let mut seen = HashSet::new();
    events
        .iter()
        .map(|event| {
            assert_eq!(event["module"], "application.launch");
            assert_eq!(event["level"], "INFO");
            let message = event["message"].as_str().expect("快照正文");
            // 相邻页不能被重复日志压缩合并，每条正文也必须满足单行和字节上限。
            assert!(seen.insert(message));
            assert!(message.len() <= 4096 && !message.contains(['\r', '\n', '\u{2028}', '\u{2029}']));
            message
        })
        .collect()
}

#[test]
fn pages_preserve_indices_and_distinguish_empty_missing_and_omitted() {
    let mut plan = json!({"env":{}, "config":{"launch":{"env":[]}}});
    // 第一项只在配置中声明，第二项显式置空，第三项由执行环境改写。
    for n in 0..130 {
        let key = format!("ENV_{n}");
        plan["config"]["launch"]["env"].as_array_mut().unwrap().push(json!({"key":key,"value":""}));
        if n != 0 {
            plan["env"][key] = json!("");
        }
    }
    plan["env"]["ENV_2"] = json!("/actual/config path");
    // 以多字节字符超过预算；分隔符后以双连字符开头的参数仍按原样保留。
    let mut args = vec![
        "/test/program".to_owned(),
        format!("--option={}", "界".repeat(150)),
        "--".into(),
        "--looksLikeFlag".into(),
        "line\nwith\u{2028}break".into(),
    ];
    args.resize(135, String::new());
    plan["command"] = json!(args);
    let events = snapshot::events(&plan, &Value::Null);
    let text = messages(&events);
    // 前十六页属于参数，后三十二页属于环境，各自只在末页注明遗漏。
    assert_eq!(text.len(), 48);
    assert_eq!(text[0], r#"argv[0..7] (total=135): "/test/program" [TRUNCATED] "--" "--looksLikeFlag" "line\nwith\u2028break" "" "" """#);
    assert_eq!(text[15], r#"argv[120..127] (total=135): "" "" "" "" "" "" "" "" [OMITTED 7]"#);
    assert_eq!(text[16], r#"env[0..3] (total=130): ENV_0=[MISSING] ENV_1="" ENV_2="/actual/config path" ENV_3="""#);
    assert_eq!(text[47], r#"env[124..127] (total=130): ENV_124="" ENV_125="" ENV_126="" ENV_127="" [OMITTED 2]"#);
}

#[test]
fn snapshot_reads_effective_values_without_enumerating_inherited_keys() {
    let plan = json!({
        "command":["/test/program","--profile","dx12","/game/cache","https://game.invalid/","","-windowed","--token","actual-session","-no-overlay"],
        "env":{"GAME_API_TOKEN":"actual-session","NOTE":"windowed mode","HOST_ONLY_TOKEN":"not selected"},
        "config":{"launch":{"env":[{"key":"GAME_API_TOKEN","value":"old-config-value"},{"key":"NOTE","value":""}]}},
        "envProvenance":{"keys":["GAME_API_TOKEN"]}
    });
    // 第一项同时来自默认配置、日志配置和游戏设置，只能在其第一次出现的位置列出一次。
    let events = snapshot::events(&plan, &json!(["GAME_API_TOKEN"]));
    assert_eq!(
        messages(&events),
        [
            r#"argv[0..7] (total=10): "/test/program" "--profile" "dx12" "/game/cache" "https://game.invalid/" "" "-windowed" "--token""#,
            r#"argv[8..9] (total=10): "actual-session" "-no-overlay""#,
            r#"env[0..1] (total=2): GAME_API_TOKEN="actual-session" NOTE="windowed mode""#,
        ]
    );
}

#[test]
fn executable_label_escapes_controls_and_applies_utf8_budget() {
    // 生命周期只展示文件名，符合长度限制的文件名不应被关键字误删。
    let name = |text: &str| snapshot::program_name(&json!(format!("/game/{text}")));
    assert_eq!(name("token=fixture.exe"), "token=fixture.exe");
    assert_eq!(name("token_cache.exe"), "token_cache.exe");
    assert_eq!(name("line\nprogram\u{2028}.exe"), r"line\u000aprogram\u2028.exe");
    // 格式控制字符既可能是单个 UTF-16 单元，也可能需要代理对。
    assert_eq!(name("x\u{200b}\u{e0001}"), r"x\u200b\udb40\udc01");
    assert_eq!(name(&"界".repeat(54)), "[TRUNCATED]");
}

fn plan(root: &Path, profile: Value, inherited: Value) -> io::Result<Value> {
    let config = config::normalize(&profile, &config::read(&profile)?)?;
    let files = json!({"executable":root.join("test.exe"),"prefix":root,"proton":root,"graphics":{}});
    // 完整经过环境合成，区分启动器默认值、继承值与玩家自定义值的来源。
    let mut plan =
        environment::build((&config, &Value::Null), (&files, environment::Scope::default()), serde_json::from_value(inherited)?)?;
    plan["config"] = config;
    plan["files"] = files;
    plan["command"] = json!(["wrapper", "test.exe"]);
    plan["commandRole"] = json!("launcherOrWrapper");
    plan["proton"] = json!({"component":"proton"});
    Ok(plan)
}

#[test]
fn vkd3d_only_replaces_the_launcher_default() -> io::Result<()> {
    let owner = tempfile::tempdir()?;
    let settings = json!({"graphics.dxvk":"DEBUG","graphics.vkd3d":"INFO"});
    let delivered = |profile, inherited| -> io::Result<Value> {
        let mut input = plan(owner.path(), profile, inherited)?;
        let (fields, _) = prepare(&mut input, &settings, &Value::Null);
        assert_eq!(fields["commandRole"], "launcherOrWrapper");
        Ok(input["env"].take())
    };
    let defaults = delivered(json!({}), json!({}))?;
    assert_eq!(defaults["VKD3D_DEBUG"], "info");
    assert_eq!(defaults["DXVK_LOG_LEVEL"], "debug");
    // 空串和显式 none 都不能被自动设置覆盖。
    for inherited in ["", "none", "trace"] {
        assert_eq!(delivered(json!({}), json!({"VKD3D_DEBUG":inherited}))?["VKD3D_DEBUG"], inherited);
    }
    let custom = json!({"launch":{"env":[{"key":"VKD3D_DEBUG","value":"none"}]}});
    assert_eq!(delivered(custom, json!({}))?["VKD3D_DEBUG"], "none");
    let disabled = delivered(json!({"runtime":{"dxvk":{"version":"disabled"}}}), json!({}))?;
    // 整个图形栈关闭时，连日志开关本身都不应出现在环境中。
    let variables = disabled.as_object().unwrap();
    assert!(!variables.contains_key("DXVK_LOG_LEVEL") && !variables.contains_key("VKD3D_DEBUG"));
    Ok(())
}

#[test]
fn wine_and_graphics_only_apply_supported_levels_and_retain_the_users_choices() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    // 只读能力标记和版本首行，夹具不具备执行权限。
    fs::write(root.path().join("proton"), "WINEDEBUG DXVK_LOG_LEVEL")?;
    fs::write(root.path().join("version"), "1794582524 Proton-11.0\nignored")?;
    let settings = json!({"runtime.wine":"INFO","runtime.wine.seh":"TRACE","graphics.dxvk":"TRACE","graphics.vkd3d":"INFO"});
    let profile = json!({"runtime":{"proton":{"disableD3d12":true}}});
    let mut input = plan(root.path(), profile, json!({}))?;
    let (fields, _) = prepare(&mut input, &settings, &json!({"version":"opaque-version"}));
    assert_eq!(fields["protonBuild"], "1794582524 Proton-11.0");
    assert_eq!(fields["applicationVersion"], "opaque-version");
    assert_eq!(fields["dxvkMode"], "bundled");
    assert_eq!(fields["vkd3dMode"], "disabled");
    assert_eq!(input["env"]["WINEDEBUG"], "-all,err+all,warn+all,err+seh,warn+seh,fixme+seh");
    assert_eq!(input["env"]["DXVK_LOG_LEVEL"], "debug");
    let requested = fields["requested"].as_array().unwrap();
    assert!(!requested.contains(&json!("VKD3D_DEBUG")));
    assert!(!input["env"].as_object().unwrap().contains_key("VKD3D_DEBUG"));
    // 手动指定的详细追踪仍按玩家设置保留。
    let profile = json!({"launch":{"env":[{"key":"WINEDEBUG","value":"trace+seh"}]}});
    let mut input = plan(root.path(), profile, json!({}))?;
    let (fields, _) = prepare(&mut input, &settings, &Value::Null);
    // 手动值不应计入本次日志适配器新申请的变量。
    assert!(!fields["requested"].as_array().unwrap().contains(&json!("WINEDEBUG")));
    assert_eq!(input["env"]["WINEDEBUG"], "trace+seh");
    Ok(())
}

#[test]
fn disabled_capture_keeps_environment_and_omits_unrelated_application_version() {
    // 自定义程序与已登记应用无关联，其版本不能作为当前选择的证据。
    let mut input = json!({"command":["/opt/custom"],"config":{"launch":{"executable":"/opt/custom","env":[]},"runtime":{"mode":"native"}},
        "files":{"executable":"/opt/custom"},"env":{"HOST_ONLY":"not selected"}});
    let env = input["env"].clone();
    let (fields, events) = prepare(&mut input, &json!({"captureOutputs":false}), &json!({"version":"another binary"}));
    assert_eq!(input["env"], env);
    assert_eq!(fields["captureUnavailable"], true);
    assert_eq!(fields["prefixKind"], "none");
    assert!(!fields.as_object().unwrap().contains_key("applicationVersion"));
    // 没有可展示的环境项时仍交付一页，不能省略整个章节。
    assert_eq!(messages(&events)[1], "env[] (total=0): [EMPTY]");
}
