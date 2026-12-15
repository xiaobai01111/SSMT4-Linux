//! 不依赖图形设备、Wine 或挂载能力，直接检查真实临时视图。
use super::*;
use sha2::{Digest, Sha256};

fn sample(data: &Path) -> io::Result<Value> {
    let body = data.join("body");
    let tool = data.join("tool.exe");
    let library = data.join("provider.dll");
    fs::create_dir(&body)?;
    fs::write(body.join("App.exe"), "body")?;
    fs::write(&tool, "SSMT4_BRIDGE_CONFIG_TOML_V4")?;
    fs::write(&library, "checked bytes")?;
    // 任务、渲染参数和适配器均与已有游戏无关。
    let digest = crate::checksum::hex(Sha256::digest(b"checked bytes"));
    let target = json!({"gameDir":body,"entry":"App.exe"});
    let files = json!({"executable":body.join("App.exe"),"cwd":body});
    let snapshot = json!({"dataDir":data,"taskId":"5","gameId":"demo","importer":"example","options":{"executable":tool},
        "dx12":{"importer":"projectbunny","argument":"-custom","version":"v1.0.0","sha256":digest},"dx12Library":library});
    let mode = MigotoMode::for_protocol(Protocol::Proxy)?;
    let (bridge, dx12) = dx12::build(&snapshot, (&target, &files), (mode, vec![]))?;
    let mut plan = json!({"bridge":bridge,"dx12":dx12,"files":files,"config":{"runtime":{"mode":"proton"}}});
    contract::complete(&mut plan, &json!({"target":target,"migoto":snapshot}), mode)?;
    for dir in ["Mods", "ShaderFixes"] {
        fs::create_dir_all(data.join("Game/5/Mod/DX12").join(dir))?;
    }
    Ok(plan)
}

#[test]
fn staging_is_private_short_lived_and_refuses_a_second_owner() -> io::Result<()> {
    let original = tempfile::tempdir()?;
    let plan = sample(original.path())?;
    let root = path(&plan["bridge"]["root"]);
    assert!(!root.try_exists()?);
    let (owner, stage) = prepare(&plan)?;
    // 暂存器只在短路径根下生成文件，入口本体所在目录不出现代理。
    assert_eq!(owner.path(), root);
    assert_eq!(fs::metadata(root)?.mode() & 0o777, 0o700);
    assert_eq!(fs::read_to_string(root.join("bridge/ssmt4-bridge.exe"))?, "SSMT4_BRIDGE_CONFIG_TOML_V4");
    // 检查实际暂存字节，防止启动计划正确但落盘时丢失依赖声明。
    let content = fs::read(root.join("bridge/bridge-config.toml"))?;
    let staged: Value = toml::from_slice(&content).map_err(io::Error::other)?;
    assert_eq!(staged, plan["bridge"]["config"]);
    assert_eq!(fs::read_to_string(root.join("runtime/d3d12.dll"))?, "checked bytes");
    assert_eq!(path(&stage["mods"]), original.path().join("Game/5/Mod/DX12/Mods"));
    assert!(!original.path().join("body/d3d12.dll").try_exists()?);
    // 同一计划的后续尝试既不能覆写也不能删除第一次创建的目录。
    let duplicate = prepare(&plan).unwrap_err();
    assert_eq!(duplicate.kind(), io::ErrorKind::AlreadyExists);
    assert!(root.join("runtime/d3dx.ini").is_file());
    owner.close()?;
    assert!(!root.try_exists()?);
    Ok(())
}

#[test]
fn rejects_foreign_target_and_discards_changed_runtime() -> io::Result<()> {
    let data = tempfile::tempdir()?;
    let mut plan = sample(data.path())?;
    let root = path(&plan["bridge"]["root"]).to_owned();
    let target = data.path().join("external");
    // 保留合法的根和 Bridge 名称，只篡改配置目标也必须整体拒绝。
    let original = plan["bridge"]["path"].take();
    plan["bridge"]["path"] = json!(target);
    let conflict = prepare(&plan).unwrap_err();
    assert!(conflict.to_string().contains("暂存路径无效"));
    assert!(!target.try_exists()?);
    assert!(!root.try_exists()?);
    // 恢复计划后的同长度替换仍须由摘要检查发现，临时根不能泄漏。
    plan["bridge"]["path"] = original;
    fs::write(data.path().join("provider.dll"), "altered bytes")?;
    let mismatch = prepare(&plan).unwrap_err();
    assert!(mismatch.to_string().contains("SHA-256"));
    assert!(!root.try_exists()?);
    Ok(())
}
