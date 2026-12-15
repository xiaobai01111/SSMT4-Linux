//! 部署只接受已发布的版本。离线预检使用真实 IPC，不执行游戏或 Windows 运行库。

use super::*;

fn prepare(home: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, ENTRY)?;
    db.execute("UPDATE game_installations SET channel='public' WHERE game_id=?1", [GAME])?;
    receipt(&data.join("Game/41"), ("Body", "public"), ENTRY)?;
    pinned_dx12_fixture(data, &db)?;
    // 导入旧选项，验证不要求玩家先处理旧目录或重新保存设置。
    let local = home.join("local runtime");
    fs::create_dir(&local).map_err(|error| format!("创建旧版运行库夹具失败 {error}"))?;
    db.execute("UPDATE migoto_importer_options SET options=json_set(options,'$.overtoneDirectory',?1)", [local.to_str()])?;
    for name in ["dxgi", "d3d12", "start"] {
        fixture_file(&local.join(format!("overtone-{name}.dll")), name)?;
    }
    // 1.0.5 旧映射没有独立签名，仍须与签名历史中的三件套匹配。
    let mapping = include_str!("../fixtures/overtone.toml");
    let source = format!("version='1.0.5'\n[[sources]]\nid='zzmi'\nname='Harbor'\ngame_id='{GAME}'\nrepo='example/harbor'\n{mapping}");
    fixture_file(&data.join("resource/3DMigoto/sources.toml"), source)?;
    Ok(data.to_owned())
}

// 保持文件名一致，只有已发布的缓存能通过部署验收。
fn copy_members(source: &Path, files: &Path) -> io::Result<()> {
    fs::create_dir_all(files)?;
    for name in ["overtone-dxgi.dll", "overtone-d3d12.dll", "overtone-start.dll"] {
        fs::copy(source.join(name), files.join(name))?;
    }
    Ok(())
}

// 用正式版本查询生成回执夹具，避免在测试中重复实现整组摘要。
fn cache_fixture(home: &Path, data: &Path, source: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
    let query = complete(app(home).args(["ui-migoto", "releases"]), &[json!({"source":source})])?;
    assert!(query.status.success(), "{}", String::from_utf8_lossy(&query.stderr));
    let rows: Value = serde_json::from_slice(&query.stdout)?;
    let row = &rows[0];
    let hex = row["sha256"].as_str().ok_or("缺少 Overtone 发行摘要")?;
    let digest = (0..64).step_by(2).map(|i| u8::from_str_radix(&hex[i..i + 2], 16)).collect::<Result<Vec<_>, _>>()?;
    let record = json!({"source":source, "sha256":digest,
        "version":{"version":row["version"],"size":row["size"],"publishedAt":row["publishedAt"]}});
    // 每个来源保留独立的版本目录，避免把编译器误写入三件套。
    let package = data.join("3DMigoto/packages").join(source).join(row["version"].as_str().ok_or("缺少版本")?);
    fs::create_dir_all(package.join("files"))?;
    fixture_file(&package.join("receipt.json"), serde_json::to_vec(&record)?)?;
    Ok(package.join("files"))
}

#[test]
fn migoto_overtone_ignores_legacy_directories_and_missing_receipts() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let data = prepare(home)?;
    let snapshot = app(home).args(["ui-migoto", "read"]).output()?;
    assert!(snapshot.status.success(), "{}", String::from_utf8_lossy(&snapshot.stderr));
    let view: Value = serde_json::from_slice(&snapshot.stdout)?;
    let options = view["importers"][0]["options"].as_object().ok_or("导入器没有设置")?;
    assert!(!options.contains_key("overtoneDirectory"));
    let local = home.join("local runtime");
    // 即使文件就位，没有发布收据也不能调用运行库或回退到保存的目录。
    let files = data.join("3DMigoto/packages/overtone/26.1211.0/files");
    copy_members(&local, &files)?;
    rejected(dx12_deployment(home, "deploy", ("41", "overtone"))?, "没有下载");
    assert!(!data.join("3DMigoto/dx12/41/overtone").exists());
    let original = fs::read(local.join("overtone-start.dll")).map_err(|error| format!("读取旧版运行库失败 {error}"))?;
    assert_eq!(original, b"start");
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_OVERTONE_DIR 指向已核对的三个官方 DLL"]
fn migoto_overtone_offline_deployment_and_native_library() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let data = prepare(home)?;
    let task = data.join("Game/41");
    let change = |action| dx12_deployment(home, action, ("41", "overtone"));
    let source = PathBuf::from(std::env::var("SSMT4_TEST_OVERTONE_DIR")?);
    let files = cache_fixture(home, &data, "overtone")?;
    copy_members(&source, &files)?;
    let result = change("deploy")?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&result.stdout)?["importers"][0]["dx12Deployments"], json!(["overtone"]));
    let profile = task.join("Mod/DX12/Overtone/Library/Example Game/overtone.profile.toml");
    // 打开原生库与部署使用同一任务路径，通用包操作不能将其视为 WWMI 的 Mods。
    let open = complete(app(home).args(["ui-migoto", "open-mod-assets"]), &[json!({"game":GAME,"task":"41","workspace":"overtone"})])?;
    assert!(open.status.success(), "{}", String::from_utf8_lossy(&open.stderr));
    assert_eq!(serde_json::from_slice::<Value>(&open.stdout)?["path"], json!(profile.parent()));
    fixture_file(&profile, "user")?;
    assert!(!task.join("Mod/DX12/Mods").exists());
    assert_eq!(mode_checks(home, "overtone")?["overtone"], "verified");
    // 部署后替换第三个文件，预检和重新部署都必须失败，撤销不依赖缓存健康。
    fixture_file(&files.join("overtone-start.dll"), "changed")?;
    assert_eq!(mode_checks(home, "overtone")?["overtone"], "missing");
    assert!(change("undeploy")?.status.success());
    // 撤销只移除部署引用，两处不同归属的文件都必须保留。
    let retained = fs::read(profile).map_err(|error| format!("读取玩家配置失败 {error}"))?;
    let cached = fs::read(files.join("overtone-start.dll")).map_err(|error| format!("读取缓存原件失败 {error}"))?;
    assert_eq!(retained, b"user");
    assert_eq!(cached, b"changed");
    rejected(change("deploy")?, "SHA-256 不匹配");
    assert!(!data.join("3DMigoto/dx12/41/overtone").exists());
    Ok(())
}

#[test]
#[ignore = "需要 SSMT4_TEST_OVERTONE_DIR 和 SSMT4_TEST_DXC_DLL 指向官方文件"]
fn migoto_overtone_upgrade_requires_separate_compiler_and_preserves_mods() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let data = prepare(home)?;
    let change = |action| dx12_deployment(home, action, ("41", "overtone"));
    let files = cache_fixture(home, &data, "overtone")?;
    copy_members(&PathBuf::from(std::env::var("SSMT4_TEST_OVERTONE_DIR")?), &files)?;
    assert!(change("deploy")?.status.success());
    let profile = data.join("Game/41/Mod/DX12/Overtone/Library/Example Game/overtone.profile.toml");
    fixture_file(&profile, "player")?;
    // 从旧三件套升级时，旧部署必须识别为过期，仍允许撤销。
    let path = data.join("resource/3DMigoto/sources.toml");
    let mapping = fs::read_to_string(&path)?;
    fixture_file(&path, format!("{mapping}\n{}", include_str!("../fixtures/overtone_compiler.toml")))?;
    let view = app(home).args(["ui-migoto", "read"]).output()?;
    let snapshot: Value = serde_json::from_slice(&view.stdout)?;
    assert_eq!(snapshot["importers"][0]["staleDeployments"], json!(["overtone"]));
    assert!(change("undeploy")?.status.success());
    rejected(change("deploy")?, "DirectX Shader Compiler");
    // 单独补齐 DXC，验证原有运行库不需要重新下载。
    let compiler = cache_fixture(home, &data, "overtone-dxc")?.join("dxcompiler.dll");
    fixture_file(&compiler, fs::read(std::env::var("SSMT4_TEST_DXC_DLL")?)?)?;
    let deployed = change("deploy")?;
    assert!(deployed.status.success(), "{}", String::from_utf8_lossy(&deployed.stderr));
    assert_eq!(mode_checks(home, "overtone")?["overtone"], "verified");
    // 正式工作器必须独立复核第四个文件；损坏时仍可撤销，原生库保留。
    fixture_file(&compiler, "invalid")?;
    assert_eq!(mode_checks(home, "overtone")?["overtone"], "missing");
    assert!(change("undeploy")?.status.success());
    let retained = fs::read(&profile)?;
    assert_eq!(retained, b"player");
    rejected(change("deploy")?, "SHA-256 不匹配");
    Ok(())
}
