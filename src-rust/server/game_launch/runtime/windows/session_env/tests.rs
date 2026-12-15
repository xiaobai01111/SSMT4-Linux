//! 环境键在隔离的游戏命令中验证，不向父进程写入环境。
use super::*;
use crate::server::migoto::Protocol;

#[test]
fn mixed_dll_rules_preserve_other_user_preferences() -> io::Result<()> {
    // 同一行中不受当前模式管理的 DLL 必须保留原值和顺序。
    let keys = environment::Bridge {
        overrides: "FIXTURE_DLL_RULES".into(),
        legacy: "FIXTURE_LEGACY".into(),
        addon: "FIXTURE_ADDON".into(),
        library: "FIXTURE_LIBRARY".into(),
        install: "FIXTURE_INSTALL".into(),
        read: "FIXTURE_RO".into(),
        write: "FIXTURE_RW".into(),
    };
    let env = json!({"FIXTURE_DLL_RULES":"*DXGI.dll,other=b;d3d12=b","FIXTURE_RO":"/external","UNRELATED":"zero"});
    let mode = MigotoMode::for_protocol(Protocol::Addon)?;
    // 改名后的覆盖变量只继承白名单中的键，独立于旧变量名。
    let env = game_environment(
        &json!({
            "env": inherited_bridge_environment(&env, &keys),
            "paths": {"root":"/session","directory":"/bridge","body":"/game","umu":true,
                "original":{"reshade":{},"client":"/client"}}
        }),
        &keys,
        mode,
    )?;
    assert_eq!(env["FIXTURE_DLL_RULES"], "other=b;d3d12=b;dxgi=n");
    assert_eq!(env["FIXTURE_RO"], "/external:/bridge");
    assert!(env["FIXTURE_LEGACY"].is_null());
    assert!(env["UNRELATED"].is_null());
    Ok(())
}

#[test]
fn container_shares_the_registered_body_and_only_required_overlays() -> io::Result<()> {
    // 宿主的写共享列表保留 Linux 路径，原生库的状态目录使用 Wine 路径。
    let input = json!({"env":{"PRESSURE_VESSEL_FILESYSTEMS_RO":"/external"},
            "paths":{"umu":true,"root":"/session","body":"/game","directory":"/bridge","overtone":{"library":"/content"}}});
    // 只读共享目录保留用户入口，写范围仅为本次会话根和当前安装的库。
    let env = dx12_environment(&input, MigotoMode::for_protocol(Protocol::Native)?)?;
    assert_eq!(env["STEAM_COMPAT_INSTALL_PATH"], "/game");
    assert_eq!(env["PRESSURE_VESSEL_FILESYSTEMS_RO"], "/external:/bridge");
    assert_eq!(env["PRESSURE_VESSEL_FILESYSTEMS_RW"], "/session/overtone:/content");
    assert_eq!(env["OVERTONE_HOME"], r"Z:\session\overtone");
    Ok(())
}
