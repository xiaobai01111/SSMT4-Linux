//! 在访问宿主或建立挂载之前即可确定的预检结果。
use super::*;

#[test]
fn unregistered_modes_stop_before_dependency_checks() -> io::Result<()> {
    let mut input = json!({"profile":{"runtime":{"mode":"native"}}});
    assert_eq!(report(&input)?, json!({"ready":false,"checks":[{"id":"runtime","status":"missing"}]}));
    // 草稿关闭开关时仍可发起预检。旧部署不能给未登记的模式授权。
    input["profile"] = json!({"launch":{"migotoMode":"dx12","migotoEnabled":false}});
    input["migoto"] = json!({"capabilities":[{"mode":"dx11"}],"deploymentError":"ignored"});
    let result = report(&input)?;
    assert_eq!(result["ready"], false);
    let checks = result["checks"].as_array().expect("逐项结果");
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0]["id"], "backend");
    assert_eq!(checks[0]["status"], "missing");
    assert!(checks[0]["detail"].as_str().unwrap().contains("未登记"));
    Ok(())
}

#[test]
fn unverified_proton_does_not_imply_missing_graphics() -> io::Result<()> {
    let proton = item("proton", Err(error("离线")));
    let runtime = json!({"mode":"proton","proton":{"disableD3d12":true}});
    // 仅明确禁用 D3D12 的选择能够在不访问 Proton 时判定失败。
    let checks = graphics_items(MigotoMode::for_protocol(Protocol::Proxy)?, &runtime, &proton);
    assert_eq!(checks[0], json!({"id":"dxvk","status":"unknown"}));
    assert_eq!(checks[1]["id"], "vkd3d");
    assert_eq!(checks[1]["status"], "missing");
    let disabled = json!({"mode":"proton","dxvk":{"version":"disabled"}});
    for check in graphics_items(MigotoMode::for_protocol(Protocol::Proxy)?, &disabled, &proton) {
        assert_eq!(check["status"], "missing");
    }
    Ok(())
}

#[test]
fn no_success_without_vulkan_evidence() {
    // 设备不可用与尚未取得枚举结果应显示不同状态。
    assert_eq!(vulkan(&json!("unavailable"))["status"], "missing");
    assert_eq!(vulkan(&Value::Null)["status"], "unknown");
    let timeout = item("mount", Err(io::ErrorKind::TimedOut.into()));
    assert_eq!(timeout["status"], "unknown");
    // 启动前直接拒绝未验证的设备，不重复建立试验挂载。
    assert_eq!(verify(&json!({"vulkan64":"unknown"})).unwrap_err().to_string(), VULKAN);
    let device = vulkan(&json!("available"));
    assert_eq!(summary(vec![device.clone()])["ready"], true);
    assert_eq!(summary(vec![device, timeout])["ready"], false);
}

#[test]
fn imported_target_conflicts_keep_both_real_paths() -> io::Result<()> {
    // 两个应用都必须存在，排除因路径本身不可读而返回的入口错误。
    let temp = tempfile::tempdir()?;
    let root = temp.path().canonicalize()?;
    let app = root.join("Game.exe");
    let other = root.join("Other.exe");
    std::fs::write(&app, [])?;
    std::fs::write(&other, [])?;
    let target = json!({"imported":true,"gameDir":root,"entry":"Game.exe"});
    let profile = json!({"launch":{"migotoMode":"dx12","executable":other}});
    let launch = config::read(&profile)?;
    let input = json!({"target":target});
    let request = Request { input: &input, launch: &launch, config: &profile, resolved: OnceCell::new() };
    let row = request.target_item();
    assert_eq!(row["status"], "missing");
    assert_eq!(row["entryConflict"], json!({"registered":app,"custom":other}));
    // 宿主已明确拒绝的入口不能再提供恢复登记操作。
    let offline = json!({"migoto":{"targetError":"登记已离线"}});
    let request = Request { input: &offline, resolved: OnceCell::new(), ..request };
    assert_eq!(request.target_item(), json!({"id":"target","status":"missing","detail":"登记已离线"}));
    Ok(())
}
