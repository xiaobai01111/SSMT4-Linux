//! 不模拟 Windows 进程，校验实际交付字节及不兼容的桥接器。
use super::*;
use serde_json::json;

#[test]
fn one_session_receives_only_its_active_loader_and_environment() -> io::Result<()> {
    let input = json!({"migoto":{"gameId":"fixture","options":{"password":"secret"}},"target":{"channel":"example"}});
    let mode = MigotoMode::try_from("overtone".to_string()).map_err(io::Error::other)?;
    // 将看起来像表头的多行输入原样送回，确保编码器没有把参数当成配置节。
    let args = json!(["", "中文 路径", "line\n[game]\n", "x\\"]);
    let mut plan = json!({"config":{"runtime":{"mode":"proton","proton":{"disableD3d12":true}}},
        "bridge":{"config":{"game":{"args":args},"signatures":{"a.dll":"signed"}}}});
    // 同一个选择由预检和计划使用，关闭依赖时不能产生可执行的配置。
    assert!(requirements(mode, &plan["config"]["runtime"]).is_err());
    plan["config"]["runtime"]["proton"]["disableD3d12"] = json!(false);
    requirements(mode, &plan["config"]["runtime"])?;
    complete(&mut plan, &input, mode)?;
    let config = &plan["bridge"]["config"];
    let bytes = encode(config)?;
    // 用户原始选项可能包含敏感内容，只有执行所需的字段可以跨越进程边界。
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("secret"));
    let decoded: Value = toml::from_str(text).map_err(io::Error::other)?;
    assert_eq!(decoded, *config);
    assert_eq!(decoded["schemaVersion"], 4);
    assert_eq!(decoded["identity"], json!({"gameId":"fixture","channel":"example"}));
    assert_eq!(decoded["loader"], json!({"id":"overtone","graphicsApi":"dx12","protocol":"native"}));
    assert_eq!(decoded["environment"]["required"], json!(["dxvk", "vkd3d"]));
    assert_eq!(decoded["game"]["args"], args);
    assert!(complete(&mut plan, &json!({}), mode).is_err());
    let mut other = input;
    other["gameId"] = json!("different");
    assert!(complete(&mut plan, &other, mode).is_err());
    Ok(())
}

#[test]
fn old_bridge_requires_redeployment_and_marker_can_cross_reads() -> io::Result<()> {
    let root = tempfile::tempdir()?;
    let file = root.path().join("test.exe");
    std::fs::write(&file, "old")?;
    assert!(compatible(&file).unwrap_err().to_string().contains("重新部署"));
    // 标记不必位于首块或对齐块边界。
    let mut data = vec![0; 16378];
    data.extend(b"SSMT4_BRIDGE_CONFIG_TOML_V4\0");
    std::fs::write(&file, data)?;
    compatible(&file)
}
