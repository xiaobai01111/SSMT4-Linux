//! 无需 FUSE 或真实游戏即可核对挂载脚本与 Windows Bridge 的参数契约。
use super::*;
use std::os::unix::fs::symlink;

// 工具名故意各不相同。互换任何两个位置都应被脚本契约测试捕获。
fn fixture() -> Value {
    // 请求里的 HOME 和 Runtime 控制字段故意与可信工作器不一致。
    json!({
        "tools":{"bwrap":"/bin/bwrap","bash":"BASH","mergerfs":"MERGER","mount":"MOUNT","stat":"STAT","unshare":"UNSHARE","setpriv":"SETPRIV"},
        "script":"MOUNT SCRIPT",
        "stage":{"body":"/stage/body","runtime":"/stage/runtime","root":"/stage","view":"/stage/view"},
        "plan":{"loader":"dx12","body":"/Game Client/Binaries","entry":"/Game Client/Binaries/Game A.exe","bodyIdentity":"44:101","entryIdentity":"44:102"},
        "env":{"PATH":"/ignored","XDG_RUNTIME_DIR":"/run/user/1000","DBUS_SESSION_BUS_ADDRESS":"bus","ELECTRON_RUN_AS_NODE":"1","GAME_ONLY":"value",
            "HOME":"/ignored","SSMT4_RUNTIME_SELECTION":"ignored","SSMT4_WORKTREE_RESOURCES":"/ignored","SSMT4_DESKTOP_PORT":"1234"},
        "command":["ssmt4-linux","game-runtime-worker","scope","session 1","--",""]
    })
}

// 将参数按第一个 -- 分开，后面的用户命令可以包含自己的分隔符。
fn mount_args(input: &Value) -> io::Result<(Vec<String>, Vec<String>)> {
    split_mount_args(mount::command(input, None)?)
}

fn split_mount_args(command: Value) -> io::Result<(Vec<String>, Vec<String>)> {
    let mut args: Vec<String> = serde_json::from_value(command)?;
    let sep = args.iter().position(|s| s == "--").expect("缺少 bwrap 分隔符");
    let script = args.split_off(sep + 1);
    args.pop();
    Ok((args, script))
}

#[test]
fn mount_script_preserves_positions_and_session_environment() -> io::Result<()> {
    let (args, script) = mount_args(&fixture())?;
    assert_eq!(args[0], "/bin/bwrap");
    // 白名单之外的环境仅由游戏进程接收。
    let start = args.iter().position(|a| a == "--clearenv").expect("挂载前清空环境");
    #[rustfmt::skip]
    assert_eq!(&args[start..], ["--clearenv","--setenv","PATH","/usr/bin:/bin",
        "--bind","/Game Client/Binaries","/stage/body","--ro-bind","/stage/runtime","/stage/runtime",
        "--setenv","XDG_RUNTIME_DIR","/run/user/1000","--setenv","DBUS_SESSION_BUS_ADDRESS","bus"]);
    // dx12-mount.sh 读取 31 个位置参数，可选项缺省时仍须占位。
    #[rustfmt::skip]
    assert_eq!(&script[..14], ["BASH","MOUNT SCRIPT","/stage/body","/stage/runtime","/stage/view",
        "/Game Client/Binaries","Game A.exe","44:101","44:102","MERGER","MOUNT","STAT","UNSHARE","SETPRIV"]);
    assert_eq!(script[14], rustix::process::getuid().as_raw().to_string());
    assert_eq!(script[15], rustix::process::getgid().as_raw().to_string());
    assert_eq!(&script[16..20], ["proxy", "", "", ""]);
    assert_eq!(&script[20..25], ["wwmi_dx12.addon64", "wwmi_dx12", "wwmi_dx12.ini", "wwmi_dx12_addon.log", "d3d12.dll"]);
    assert_eq!(script[25], "d3d12.dll\nd3dx.ini\nmods\nshaderfixes");
    assert_eq!(&script[26..28], ["d3d12.dll\nd3dx.ini", "Mods\nShaderFixes"]);
    assert_eq!(&script[33..], ["ssmt4-linux", "game-runtime-worker", "scope", "session 1", "--", ""]);
    Ok(())
}

#[test]
fn mount_hands_only_the_pinned_context_to_the_native_worker() -> io::Result<()> {
    use crate::server::filesystem::runtime::release::{LEGACY_SELECTION_ENV, SELECTION_ENV};

    let input = fixture();
    let (base, base_script) = mount_args(&input)?;
    // 两种令牌都须携带完整摘要，不能重新解析当前活动版本。
    for source in ["bundled", "release"] {
        let pin = format!("{source}:{}", "a".repeat(64));
        let mut worker = std::process::Command::new("/trusted/ssmt4-linux");
        worker.env_clear().env("HOME", "/trusted/home dir").env(SELECTION_ENV, &pin).env_remove(LEGACY_SELECTION_ENV).args([
            "game-runtime-worker",
            "scope",
            "/trusted/session dir",
        ]);
        // 仅需重新打开工作树时才携带成对的开发环境设置。
        if source == "bundled" {
            worker.env("SSMT4_WORKTREE_RESOURCES", "/trusted/worktree/resource").env("SSMT4_DESKTOP_PORT", "34768");
        }
        let (args, script) = split_mount_args(mount::command(&input, Some(&worker))?)?;
        // 额外项必须位于 bwrap 的环境段，路径中的空格也应保留在单个参数内。
        assert_eq!(&args[..base.len()], base);
        let (entries, rest) = args[base.len()..].as_chunks::<3>();
        assert!(rest.is_empty());
        let extra: std::collections::BTreeMap<_, _> = entries
            .iter()
            .map(|entry| {
                assert_eq!(entry[0], "--setenv");
                (entry[1].as_str(), entry[2].as_str())
            })
            .collect();
        let mut expected = std::collections::BTreeMap::from([("HOME", "/trusted/home dir"), (SELECTION_ENV, pin.as_str())]);
        if source == "bundled" {
            expected.extend([("SSMT4_WORKTREE_RESOURCES", "/trusted/worktree/resource"), ("SSMT4_DESKTOP_PORT", "34768")]);
        }
        assert_eq!(extra, expected);
        assert_eq!(args.len(), base.len() + 3 * expected.len());
        // shell 的位置参数保留原契约，可信助手取代请求里的探测命令。
        assert_eq!(&script[..33], &base_script[..33]);
        assert_eq!(&script[33..], ["/trusted/ssmt4-linux", "game-runtime-worker", "scope", "/trusted/session dir"]);
    }
    Ok(())
}

#[test]
fn mount_rechecks_late_collisions_before_running_any_tools() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let body = temp.path().canonicalize()?;
    let app = body.join("Game A.exe");
    fs::write(&app, [])?;
    let mut input = fixture();
    let target = json!({"gameDir":body,"entry":"Game A.exe"});
    let files = json!({"executable":app,"cwd":body});
    input["plan"] = dx12::entry_info(&target, &files, MigotoMode::for_protocol(Protocol::Proxy)?)?;
    input["stage"]["body"] = json!(body);
    input["tools"]["stat"] = json!("/usr/bin/stat");
    input["tools"]["setpriv"] = json!("/usr/bin/false");
    let (_, script) = mount_args(&input)?;
    // 在身份和槽位预检之后放入异大小写的悬空链接。命令不可到达实际挂载或游戏启动。
    symlink("missing", body.join("D3DX.INI"))?;
    let output = std::process::Command::new("/usr/bin/bash")
        .env_clear()
        .args(["-c", include_str!("dx12-mount.sh"), "mount-test"])
        .args(&script[2..])
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("D3DX.INI"));
    assert!(body.join("D3DX.INI").is_symlink());
    // 不能通过替换计划描述绕开当前加载器的槽位保护。
    input["plan"]["overtone"] = json!({});
    assert!(mount_args(&input).is_err());
    Ok(())
}

#[test]
fn probe_and_launch_share_workspace_and_hidden_packages() -> io::Result<()> {
    let mut input = fixture();
    let mods = "/task/Mod/DX12/Mods";
    let shaders = "/task/Mod/DX12/ShaderFixes";
    input["stage"]["mods"] = json!(mods);
    input["stage"]["shaders"] = json!(shaders);
    input["stage"]["hidden"] = json!([".disabled"]);
    let (args, script) = mount_args(&input)?;
    // 同一禁用包在视图和源工作区都不可见。
    assert!(args.windows(3).any(|w| w == ["--ro-bind", mods, "/stage/runtime/Mods"]));
    assert!(args.windows(3).any(|w| w == ["--ro-bind", shaders, "/stage/runtime/ShaderFixes"]));
    for hidden in ["/stage/runtime/Mods/.disabled", "/task/Mod/DX12/Mods/.disabled"] {
        assert!(args.windows(2).any(|w| w == ["--tmpfs", hidden]));
    }
    // 预检仅替换尾部命令，带空格的探测语句必须原样交付。
    input["command"] = json!(["probe", "-ec", "test -r file"]);
    // 探测请求显式携带 false，正式请求则省略整个字段。
    input["plan"]["overtone"] = json!(false);
    let (probe, check) = mount_args(&input)?;
    assert_eq!(args, probe);
    assert_eq!(&script[..33], &check[..33]);
    assert_eq!(&check[33..], ["probe", "-ec", "test -r file"]);
    Ok(())
}

#[test]
fn original_plugin_binds_client_and_distinguishes_managed_addon() -> io::Result<()> {
    let mut input = fixture();
    input["plan"]["loader"] = json!("wwmi-dx12");
    input["plan"]["original"] = json!({"client":"/Game Client"});
    input["stage"]["addon"] = json!({"directory":"/custom/addons","iniPath":"/custom/ReShade.ini"});
    input["stage"]["cache"] = json!("/task/cache");
    input["stage"]["engineIni"] = json!("Saved/Config/Engine.ini");
    input["stage"]["clientIdentity"] = json!("44:100");
    let (args, script) = mount_args(&input)?;
    // 插件源只读，缓存允许写回。入口相对客户端根计算。
    assert!(args.windows(3).any(|w| w == ["--bind", "/task/cache", "/stage/plugin-cache"]));
    assert!(args.windows(3).any(|w| w == ["--ro-bind", "/custom/addons", "/stage/addon-base"]));
    assert_eq!(&script[5..7], ["/Game Client", "Binaries/Game A.exe"]);
    assert_eq!(&script[16..20], ["addon", "/custom/ReShade.ini", "Saved/Config/Engine.ini", "44:100"]);
    // 托管插件不绑定外部目录，临近的同名前缀目录不属于客户端。
    input["stage"].as_object_mut().expect("暂存配置").retain(|key, _| key != "addon");
    input["plan"]["original"]["reshade"] = json!({});
    let (args, script) = mount_args(&input)?;
    assert!(!args.iter().any(|s| s == "/stage/addon-base"));
    assert_eq!(&script[16..18], ["addon-managed", ""]);
    input["plan"]["entry"] = json!("/Game Client Copy/Game A.exe");
    assert!(inspect("dx12-mount", &input).is_err());
    Ok(())
}

#[test]
fn overtone_compiler_selects_its_own_slots() -> io::Result<()> {
    let mut input = fixture();
    input["plan"]["loader"] = json!("overtone");
    input["plan"]["overtone"] = json!({});
    input["env"] = json!({"XDG_RUNTIME_DIR":""});
    let (args, script) = mount_args(&input)?;
    // 空值不会覆盖净化后的环境。
    assert!(!args.iter().any(|s| s == "XDG_RUNTIME_DIR"));
    assert_eq!(script[16], "native");
    input["plan"]["overtone"]["compiler"] = json!({"name":"compiler"});
    assert_eq!(mount_args(&input)?.1[16], "native-compiler");
    Ok(())
}

#[test]
fn assets_skip_only_disabled_top_level_directories() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let dir = temp.path().canonicalize()?;
    let input = json!({"directory":dir,"hidden":[".disabled"]});
    fs::create_dir(dir.join(".disabled"))?;
    symlink("missing", dir.join(".disabled/mod"))?;
    inspect("dx12-assets", &input)?;
    // 已启用包内同名目录并未被挂载脚本遮蔽，必须检查。
    fs::create_dir_all(dir.join("enabled/.disabled"))?;
    symlink("missing", dir.join("enabled/.disabled/mod"))?;
    assert!(inspect("dx12-assets", &input).is_err());
    Ok(())
}

#[test]
fn target_identity_and_working_directory_follow_selected_mode() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let body = root.join("Binaries");
    fs::create_dir(&body)?;
    let app = body.join("Game A.exe");
    fs::write(&app, [])?;
    let target = json!({"gameDir":root,"entry":"Binaries/Game A.exe"});
    let mut files = json!({"executable":app,"cwd":root});
    let plan = dx12::entry_info(&target, &files, MigotoMode::try_from("dx12".to_owned()).unwrap())?;
    // 大 inode 以字符串传递，避免跨 JSON 边界丢失精度。
    for (key, path) in [("bodyIdentity", &body), ("entryIdentity", &app)] {
        let info = path.metadata()?;
        assert_eq!(plan[key], format!("{}:{}", info.dev(), info.ino()));
    }
    assert!(dx12::entry_info(&target, &files, MigotoMode::try_from("zzmidx12".to_owned()).unwrap()).is_err());
    files["cwd"] = json!(body);
    dx12::entry_info(&target, &files, MigotoMode::try_from("zzmidx12".to_owned()).unwrap())?;
    // 悬空链接占用配置槽位，但不影响未使用该槽位的协议。
    symlink("missing", body.join("D3DX.INI"))?;
    assert!(dx12::entry_info(&target, &files, MigotoMode::try_from("dx12".to_owned()).unwrap()).is_err());
    dx12::entry_info(&target, &files, MigotoMode::try_from("overtone".to_owned()).unwrap())?;
    Ok(())
}

#[test]
fn direct_preview_uses_manifest_argument_and_preserves_task_id() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let app = root.join("Game A.exe");
    fs::write(&app, [])?;
    let target = json!({"gameDir":root,"entry":"Game A.exe"});
    let files = json!({"executable":app,"cwd":root});
    let snapshot = json!({"dataDir":root,"taskId":"9007199254740993","importer":"custom","dx11":{"argument":"-custom-renderer"},
        "options":{"arguments":"-dx12 \"\"","method":"shell","priority":"belowNormal","timeout":120,"injection":"hook"}});
    // 夹具显式选用已登记的导入协议，不能借工作区名称选择实现。
    let bridge = direct::build(
        &snapshot,
        (&target, &files),
        (MigotoMode::for_protocol(Protocol::Importer)?, vec!["two words".to_owned(), "-dx11".to_owned()]),
    )?;
    let game = &bridge["config"]["game"];
    // 游戏参数与附加参数中的冲突选项都由当前清单覆盖。
    assert_eq!(game["start_args"], json!([r#""two words""#, r#""""#, "-custom-renderer"]));
    assert_eq!(game["process_start_method"], "Shell");
    assert_eq!(game["process_priority"], "Below Normal");
    assert_eq!(bridge["argv"][0], json!(root.join("3DMigoto/9007199254740993/ssmt4-bridge.exe")));
    // 命令预览不得创建部署目录。
    assert!(!root.join("3DMigoto").exists());
    Ok(())
}
