//! 发布用真实目录，测试不会加载游戏、Bridge 或任何 Windows 动态库。
use super::*;
use std::{env, os::unix::fs::symlink};
use tempfile::tempdir;

fn put(path: &Path, data: &[u8]) -> io::Result<()> {
    fs::create_dir_all(path.parent().expect("测试路径"))?;
    fs::write(path, data)?;
    Ok(())
}

// 最小导入器应同时提供根配置与核心目录，两者都不是单独的 Mod。
fn importer(root: &Path) -> io::Result<PathBuf> {
    let package = root.join("source");
    put(&package.join("Core/base.ini"), b"[Constants]")?;
    put(&package.join(&importer_layout()?.config), b"[Loader]")?;
    Ok(package)
}

#[test]
fn import_excludes_user_content_and_rejects_linked_files() -> io::Result<()> {
    let temp = tempdir()?;
    let package = importer(temp.path())?;
    // 混入的同名 DLL、用户内容和自动更新指令均不能随导入器发布。
    for name in ["D3D11.DLL", "Mods/keep.ini", ".Mods/file", "shaderFixes/a", "Core/AUTO_UPDATE.xcmd"] {
        put(&package.join(name), b"excluded")?;
    }
    let source = open_existing(&package)?;
    let target = tempdir()?;
    let mut files = Vec::new();
    importer_files(&source, &open_existing(target.path())?, &mut files)?;
    // 实际部署的回执同样只登记复制成功的相对路径。
    files.sort();
    assert_eq!(files, ["Importer/Core/base.ini", "Importer/d3dx.ini"]);
    assert!(!target.path().join("Mods").try_exists()?);
    // 普通资源不能通过链接从选定目录外带入。
    symlink(package.join(&importer_layout()?.config), package.join("Core/link"))?;
    let other = tempdir()?;
    let failure = importer_files(&source, &open_existing(other.path())?, &mut Vec::new()).unwrap_err();
    assert!(failure.to_string().contains("链接"));
    Ok(())
}

#[test]
fn invalid_signed_library_never_publishes_a_task() -> io::Result<()> {
    let root = tempdir()?;
    let data = root.path();
    let library = data.join("libraries");
    let bridge = data.join("bridge.exe");
    put(&bridge, b"fixture")?;
    // 目录和文件名都正确，只有清单签名无效。试图在清单内提供替代公钥也无效。
    put(&library.join(packages::MANIFEST), br#"{"signatures":{"d3d11.dll":"AA=="},"key":"invalid"}"#)?;
    for name in &importer_layout()?.libraries {
        put(&library.join(name), b"unsigned")?;
    }
    let sources = Sources { importer: importer(data)?, library, bridge: &bridge };
    // 通过真实发布流程核对拒绝原因，失败不能发布可见的任务槽。
    let error =
        install(data, ("42", MigotoMode::for_protocol(Protocol::Importer)?), (sources, "sample", &Versions::default())).unwrap_err();
    assert!(error.to_string().contains("签名无效"), "{error}");
    assert!(!data.join("3DMigoto/42").try_exists()?);
    Ok(())
}

// 真实验签路径必须使用官方夹具，不能更换生产密钥让测试通过。
pub(crate) fn signed(data: &Path) -> io::Result<PathBuf> {
    let library = env::var_os("SSMT4_TEST_XXMI_DIR").ok_or_else(|| invalid("缺少正式签名库夹具"))?;
    let bridge = data.join("bridge.exe");
    put(&bridge, b"SSMT4_BRIDGE_CONFIG_TOML_V4")?;
    let sources = Sources { importer: importer(data)?, library: library.into(), bridge: &bridge };
    let versions = Versions { library: "v1".into(), importer: "v2".into() };
    install(data, ("42", MigotoMode::for_protocol(Protocol::Importer)?), (sources, "sample", &versions))?;
    // 已发布的部署不再依赖原始 Bridge 和导入器路径。
    fs::remove_file(bridge)?;
    fs::rename(data.join("source"), data.join("offline"))?;
    Ok(data.join("3DMigoto/42"))
}

fn read(dir: &Path) -> io::Result<Value> {
    let bytes = fs::read(dir.join("deployment.json"))?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[test]
#[ignore = "需要 SSMT4_TEST_XXMI_DIR 指向正式签名的 XXMI 发布目录"]
fn offline_launch_repairs_only_registered_libraries() -> io::Result<()> {
    let temp = tempdir()?;
    let data = temp.path();
    let user = data.join("Game/42/Mod/DX11/Mods/personal.ini");
    put(&user, b"player")?;
    let dir = signed(data)?;
    let record = read(&dir)?;
    let mut old = record.clone();
    let dll = "Importer/d3dcompiler_47.dll";
    // 旧版回执将部分库登记为 Bridge 输出。历史优化器缓存不能成为新安装项。
    old["installed"].as_array_mut().unwrap().retain(|name| name != dll);
    old["bridgeOutputs"] = json!([dll, "optimizer/unrelated", "bridge/bridge-output.log"]);
    put(&dir.join("deployment.json"), &serde_json::to_vec(&old)?)?;
    fs::remove_file(dir.join(dll))?;
    put(&dir.join("optimizer/unrelated"), b"keep")?;
    let request = json!({"kind":"libraries","dataDir":data,"taskId":"42","importer":"sample"});
    let error = check(&request).unwrap_err();
    assert!(error.to_string().contains("缺少已签名副本"));
    assert!(!dir.join(dll).try_exists()?);
    // 检查保持只读。启动才可补库，并原样保留包版本和其他元数据。
    let unchanged = read(&dir)?;
    assert_eq!(unchanged, old);
    prepare(data, ("42", "SAMPLE", MigotoMode::for_protocol(Protocol::Importer)?))?;
    // 预期签名独立取自原始发布清单，三个私有副本应逐字节相同。
    let signatures = check(&request)?;
    let manifest = fs::read(dir.join(&importer_layout()?.library_folder).join(packages::MANIFEST))?;
    let official: Value = serde_json::from_slice(&manifest)?;
    for name in &importer_layout()?.libraries {
        assert_eq!(signatures[name], official["signatures"][name]);
        let source = fs::read(dir.join(&importer_layout()?.library_folder).join(name))?;
        let private = fs::read(dir.join(&importer_layout()?.folder).join(name))?;
        assert_eq!(source, private);
    }
    // 旧日志依然归旧回执，外部文件没有进入新清单。
    let mut expected = record;
    expected["bridgeOutputs"] = json!(["bridge/bridge-output.log"]);
    let migrated = read(&dir)?;
    assert_eq!(migrated, expected);
    assert!(dir.join("optimizer/unrelated").is_file());
    assert!(user.is_file());
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_XXMI_DIR 指向正式签名的 XXMI 发布目录"]
fn conflicting_private_copy_prevents_partial_repairs() -> io::Result<()> {
    let temp = tempdir()?;
    let data = temp.path();
    let dir = signed(data)?;
    let request = || prepare(data, ("42", "sample", MigotoMode::for_protocol(Protocol::Importer)?));
    let direct = dir.join("Importer/d3d11.dll");
    let compiler = dir.join("Importer/d3dcompiler_47.dll");
    let receipt = dir.join("deployment.json");
    let original = fs::read(&receipt)?;
    // 完整库可以兼容旧版无回执部署，缺失副本却不能凭扫描结果补建。
    fs::remove_file(&receipt)?;
    request()?;
    fs::remove_file(&direct)?;
    let missing = request().unwrap_err();
    assert!(missing.to_string().contains("确认归属"));
    // 恢复回执也不授权覆盖已存在的未知内容。
    put(&receipt, &original)?;
    put(&compiler, b"unknown")?;
    let modified = request().unwrap_err();
    assert!(modified.to_string().contains("签名无效"));
    assert!(!direct.try_exists()?);
    // 同名链接以及在 Wine 下等价的大小写别名都不能被自动替换。
    fs::remove_file(&compiler)?;
    symlink(dir.join("XXMI/d3dcompiler_47.dll"), &compiler)?;
    let link = request().unwrap_err();
    assert!(link.to_string().contains("缺少有效"));
    fs::rename(&compiler, dir.join("Importer/D3DCOMPILER_47.DLL"))?;
    let conflict = request().unwrap_err();
    assert!(conflict.to_string().contains("路径冲突"));
    assert!(!direct.try_exists()?);
    Ok(())
}
