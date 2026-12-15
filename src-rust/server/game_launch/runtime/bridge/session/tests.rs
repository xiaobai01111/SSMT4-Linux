//! 用真实宿主计划和 Unix 套接字验证前置脚本的交接时机，不执行任何游戏。
use super::*;
use std::{io::Read, os::unix::net::UnixStream};

fn sample(data: &Path) -> io::Result<Value> {
    let executable = data.join("App.exe");
    fs::write(&executable, "game")?;
    // 合成清单仅声明协议参数，不依赖受支持游戏的名称或编号。
    let snapshot = json!({"taskId":"42","dataDir":data,"gameId":"game","importer":"sample","dx11":{"argument":"-test"},
        "options":{"delay":375,"timeout":60},"optimizeDx11Ini":true});
    let files = json!({"executable":executable,"cwd":data});
    let target = json!({"gameDir":data,"entry":"App.exe"});
    let mode = MigotoMode::for_protocol(Protocol::Importer)?;
    let mut input = json!({"plan":{"config":{"runtime":{"mode":"proton"}},"files":files,"resolution":{"width":2400,"height":1350}},"migoto":snapshot,"target":target});
    let mut plan = input["plan"].take();
    attach(&mut plan, &input, (mode, vec![]))?;
    input["plan"] = plan;
    Ok(input)
}

// 工作器仅建立连接，不发送配置、命令、路径或用户输入。
fn ready(root: &Path) -> io::Result<Value> {
    let mut client = UnixStream::connect(root.join("ready.sock"))?;
    // 超时代表宿主没有正确结束单次响应，测试不能无限等待。
    client.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reply = String::new();
    client.read_to_string(&mut reply)?;
    Ok(serde_json::from_str(&reply)?)
}

#[test]
fn pre_script_failure_and_user_stop_cancel_pending_handshake() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let input = sample(data.path())?;
    let root = path(&input["plan"]["bridge"]["runtimeDir"]);
    // 取消不能掩盖原始的脚本错误。没有一次正常就绪也不能上报游戏成功启动。
    let failure = run(&input, || false, || Err(error("pre_script"))).unwrap_err();
    assert_eq!(failure.to_string(), "pre_script");
    assert!(!root.try_exists()?);
    assert!(run(&input, || false, || Ok(Value::Null)).is_err());
    // 停止标记允许工作器在交付文件前正常结束。
    run(&input, || true, || Ok(Value::Null))?;
    assert!(!root.try_exists()?);
    Ok(())
}

#[test]
fn conflict_created_by_pre_script_reaches_worker_and_host() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let input = sample(data.path())?;
    let root = path(&input["plan"]["bridge"]["runtimeDir"]);
    let player = data.path().join("D3DX.INI");
    let result = run(
        &input,
        || false,
        || {
            assert_eq!(fs::metadata(root)?.mode() & 0o777, 0o700);
            fs::write(&player, "player")?;
            // 就绪通知后才检查游戏目录。此时存在的配置不能被藏在挂载视图下。
            let response = ready(root)?;
            assert!(response["error"].as_str().is_some_and(|e| e.contains("已存在 d3dx.ini")));
            assert!(!root.join("bridge-config.toml").try_exists()?);
            assert!(ready(root).is_err());
            Ok(Value::Null)
        },
    );
    assert!(result.unwrap_err().to_string().contains("已存在 d3dx.ini"));
    assert_eq!(fs::read_to_string(player)?, "player");
    assert!(!root.try_exists()?);
    Ok(())
}

#[test]
fn busy_directory_is_never_adopted_or_cleaned() -> io::Result<()> {
    // 预占路径由独立所有者负责释放，不能被失败的会话提前回收。
    let owner = tempfile::tempdir_in("/tmp")?;
    let input = json!({"plan":{"bridge":{"runtimeDir":owner.path()}}});
    let other = owner.path().join("keep");
    fs::write(&other, "owner")?;
    // 发现同名目录必须在启动工作器前停止。
    assert!(run(&input, || false, || panic!("不能执行")).is_err());
    assert_eq!(fs::read_to_string(other)?, "owner");
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_XXMI_DIR 指向正式签名的 XXMI 发布目录"]
fn signed_configuration_lives_through_post_script_only() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let input = sample(data.path())?;
    migoto::dx11::signed(data.path())?;
    let bridge = &input["plan"]["bridge"];
    let root = path(&bridge["runtimeDir"]);
    let player = path(&bridge["paths"]["mods"]).join("personal.ini");
    fs::create_dir_all(player.parent().expect("Mod 工作区"))?;
    fs::write(&player, "CheckTextureOverride = ps-t0\n")?;
    run(
        &input,
        || false,
        || {
            assert!(!path(&bridge["ini"]).try_exists()?);
            // 启动过程必须使用真实签名校验，保留原始模板。
            assert_eq!(ready(root)?, json!({"ready":true}));
            let rendered = fs::read_to_string(path(&bridge["ini"]))?;
            assert!(rendered.contains("screen_width = 2400") && rendered.contains("target = App.exe"));
            assert_eq!(fs::read_to_string(path(&bridge["paths"]["ini"]))?, "[Loader]");
            let config: Value = toml::from_slice(&fs::read(path(&bridge["path"]))?).map_err(io::Error::other)?;
            assert!(config["signatures"]["d3d11.dll"].is_string());
            assert_eq!(config["game"], bridge["config"]["game"]);
            Ok(Value::Null)
        },
    )?;
    // 持久优化与会话文件有不同的所有权。
    assert_eq!(fs::read_to_string(player)?, "; CheckTextureOverride = ps-t0\n");
    assert!(!root.try_exists()?);
    Ok(())
}
