//! 用本地发行缓存与真实安装登记验证部署身份、模式隔离和显式撤销。
use super::*;

// 合成下载回执与正文，使用官方发行方规则但不访问 GitHub。
pub(super) fn pinned_dx12_fixture(data: &Path, db: &Connection) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    // 最小 PE 镜像只提供架构证据；测试不需要执行真正的游戏 DLL。
    let mut image = [0u8; 512];
    image[..2].copy_from_slice(b"MZ");
    image[0x3c..0x40].copy_from_slice(&0x80u32.to_le_bytes());
    image[0x80..0x86].copy_from_slice(b"PE\0\0\x64\x86");
    image[0x94..0x9a].copy_from_slice(b"\xf0\0\x22\x20\x0b\x02");
    let release = data.join("3DMigoto/packages/projectbunny/v1.3.28");
    let adapter = data.join("3DMigoto/packages/zzmidx12/V0.1.0");
    let library = release.join("files/d3d12.dll");
    let ini = adapter.join("files/d3dx.ini");
    let ini_text = b"[Loader]\n[Include]\n";
    let published_at = "2026-01-01T00:00:00Z";
    // 发布标记同时出现在缓存回执和清单；单靠 DLL 文件名不能证明版本。
    for (folder, source, tag) in [(&release, "projectbunny", "v1.3.28"), (&adapter, "zzmidx12", "V0.1.0")] {
        fs::create_dir_all(folder.join("files"))?;
        let mut record = json!({"source":source,"version":{"version":tag,"size":42,"publishedAt":published_at}});
        // ProjectBunny 固定了归档摘要；适配器则通过有效载荷摘要验证实际 INI。
        if source == "projectbunny" {
            record["sha256"] = json!(vec![0xaau8; 32]);
        }
        fixture_file(&folder.join("receipt.json"), serde_json::to_vec(&record)?)?;
    }
    fixture_file(&library, image)?;
    fixture_file(&ini, ini_text)?;
    // 此处模拟升级前的未签名映射，仍需要校验受保护的仓库和模板。
    let directory = data.join("resource/3DMigoto");
    fs::create_dir_all(&directory)?;
    fixture_file(
        &directory.join("sources.toml"),
        format!(
            r#"version='1.0.5'
               [[sources]]
               id='zzmi'
               name='Harbor'
               game_id='{GAME}'
               repo='example/harbor'
               dx12_package='projectbunny'
               [sources.dx12]
               argument='-use-d3d12'
               version='v1.3.28'
               sha256='{}'
               [sources.dx12.adapter]
               id='zzmidx12'
               version='V0.1.0'
               sha256='{}'
               [[sources]]
               id='projectbunny'
               name='ProjectBunny'
               provider='github_releases'
               repo='StarBobis/ProjectBunny'
               [sources.assets]
               x86_64=['ProjectBunny-PACKAGE-{{tag}}.zip']
               [sources.pinned]
               version='v1.3.28'
               size=42
               sha256='{PLAN}'
               published_at='{published_at}'
               [[sources]]
               id='zzmidx12'
               name='ZZMIDX12'
               provider='github_releases'
               repo='StarBobis/ZZMIDX12-Package'
               [sources.assets]
               x86_64=['ZZMIDX12-Package-{{tag}}.zip']
            "#,
            digest(&image),
            digest(ini_text)
        ),
    )?;
    // 本机 Bridge 只需能被预检定位；不会执行夹具中的文件。
    let bridge = data.join("ssmt4-bridge.exe");
    fixture_file(&bridge, "SSMT4_BRIDGE_CONFIG_TOML_V4")?;
    let options = json!({"executable":bridge,"packageDirectory":"","libraryDirectory":"",
        "arguments":"","method":"direct","priority":"normal","delay":500,"timeout":60,"injection":"direct",
        "forceRendering":false,"silentWarnings":true,"hunting":false,"exportShaders":false,"callLogging":false,"debugLogging":false});
    let inserted = db.execute("INSERT INTO migoto_importer_options VALUES('zzmi',?1)", [options.to_string()])?;
    assert_eq!(inserted, 1);
    Ok((library, ini))
}

#[test]
fn migoto_check_does_not_use_cached_dll_or_cache_publisher_route() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, ENTRY)?;
    // 使用要求发行方启动器的真实安装收据，和普通渠道区别开。
    pinned_dx12_fixture(data, &db)?;
    // 文件已经下载，但发行方入口仍不能部署，依赖报告也不能使用缓存代替部署。
    rejected(dx12_deployment(home, "deploy", ("41", "dx12"))?, "发行方启动链");
    let draft = json!({"launch":{"migotoEnabled":false,"migotoMode":"dx12"}});
    let output = profile_reply(home, "migoto-check", &draft)?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let report: Value = serde_json::from_slice(&output.stdout)?;
    // 依赖报告按 ID 展示，不能依赖某一行恰好出现在固定位置。
    let checks = report["checks"].as_array().ok_or_else(|| io::Error::other("检查回执缺少依赖项"))?;
    let status = |id| checks.iter().find(|row| row["id"] == id).and_then(|row| row["status"].as_str());
    assert!(matches!(status("target"), Some("missing" | "unknown")), "{report}");
    assert_eq!(status("deployment"), Some("missing"), "{report}");
    assert_eq!(status("projectbunny"), None, "{report}");
    assert_eq!(status("bridge"), Some("verified"), "{report}");
    assert_eq!(report["ready"], false);
    assert_read_only_check(&db, data)
}

pub(super) fn dx12_deployment(home: &Path, action: &str, (task, mode): (&str, &str)) -> io::Result<Output> {
    // 撤销以当前任务和模式定位；只有部署请求可选择所需包。
    let mut request = json!({"importer":"zzmi","taskId":task,"mode":mode});
    if action == "deploy" {
        request["packages"] = json!({"library":"","importer":""});
    }
    // 部署和撤销仅依赖后端。明确移除 Node，让回退到工作器的改动在此处失败。
    complete(app(home).env_remove("SSMT4_RUNTIME_NODE").args(["ui-migoto", action]), &[request])
}

#[path = "runtime_capture_overtone.rs"]
mod overtone;

fn public_dx12(data: &Path, db: &Connection) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    register_source(data, db)?;
    install(data, db, ENTRY)?;
    // 切到允许部署的普通渠道；SQLite 和磁盘回执必须一起更新。
    let changed = db.execute("UPDATE game_installations SET channel='public' WHERE game_id=?1", [GAME])?;
    assert_eq!(changed, 1);
    receipt(&data.join("Game/41"), ("Body", "public"), ENTRY)?;
    pinned_dx12_fixture(data, db)
}

#[test]
fn profile_edit_conflict_keeps_deployment_and_recovery_generation() -> TestResult {
    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let db = fixture_database(home)?;
    // 配置根核对完毕后，再按真实启动流程建立恢复索引和卷身份。
    let bootstrap = app(home).output()?;
    assert!(bootstrap.status.success(), "{}", String::from_utf8_lossy(&bootstrap.stderr));
    let data = home.join(".SSMT4-Linux");
    let (library, _) = public_dx12(&data, &db)?;
    let submit = |action, payload: &Value| -> Result<Value, Box<dyn std::error::Error>> {
        let output = profile_reply(home, action, payload)?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        Ok(serde_json::from_slice(&output.stdout)?)
    };
    // 两个编辑器都从已开启的档案出发。另一端先改名，旧窗口同时改名并关闭开关。
    let old = json!({"info":{"displayName":"old"},"launch":{"migotoEnabled":true,"migotoMode":"dx12"},"runtime":{}});
    assert_eq!(submit("save", &old)?, old);
    let deployed = dx12_deployment(home, "deploy", ("41", "dx12"))?;
    assert!(deployed.status.success(), "{}", String::from_utf8_lossy(&deployed.stderr));
    let mode = data.join("3DMigoto/dx12/41/dx12");
    let receipt = fs::read(mode.join("deployment.json"))?;
    let mut latest = old.clone();
    latest["info"]["displayName"] = json!("new");
    assert_eq!(submit("save", &latest)?, latest);
    // 同时检查头、上一代、代次和待确认回执，防止冲突后的无效发布。
    let index = Connection::open_with_flags(data.join("Metadata/index.sqlite3"), rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let sql = "SELECT current,previous,generation,(SELECT count(*) FROM receipts)
               FROM heads WHERE kind='game_launch_profiles' AND key=?1";
    let head = || -> rusqlite::Result<(String, String, i64, i64)> { index.query_row(sql, [GAME], |row| row.try_into()) };
    let before = head()?;
    assert_eq!(before.3, 0);
    let mut draft = old.clone();
    draft["info"]["displayName"] = json!("stale");
    draft["launch"]["migotoEnabled"] = json!(false);
    let edit = |expected, draft| submit("edit", &json!({"expected":expected,"draft":draft,"defaults":old,"replace":[]}));
    for (input, conflict) in [(&draft, true), (&old, false)] {
        assert_eq!(edit(&old, input)?, json!({"profile":latest,"conflict":conflict}));
        assert_eq!(head()?, before);
        assert_eq!(fs::read(mode.join("deployment.json"))?, receipt);
        assert_eq!(fs::canonicalize(mode.join("dx12Library"))?, library);
    }
    // 使用新基线重试应当确实撤销该部署，排除“本来就无法清理”的假阳性。
    assert_eq!(edit(&latest, &draft)?, json!({"profile":draft,"conflict":false}));
    assert!(!mode.exists());
    assert_eq!(head()?.2, before.2 + 1);
    Ok(())
}

#[test]
fn migoto_dx12_deploys_and_cancels_each_mode_offline() -> TestResult {
    use rustix::fs::{FlockOperation, flock};

    let dir = tempfile::tempdir()?;
    let home = dir.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    let task = data.join("Game/41");
    let (library, ini) = public_dx12(data, &db)?;
    let original = fs::read(&library)?;
    // 缓存字节独立于部署目录，模拟改动和撤销完成后都要能读到原件。
    // 用户启用包、禁用包和目录偏好均独立于可撤销的部署文件。
    let assets = [
        "Mod/DX11/Mods",
        "Mod/DX11/Mods/.Mods/Test.disable",
        "Mod/DX11/ShaderFixes",
        "Mod/DX12/Mods",
        "Mod/DX12/Mods/.Mods/Test.disable",
        "Mod/DX12/ShaderFixes",
        "Mod/.config",
    ];
    // 分别记录两种模式的用户目录，取消单个模式时不能清理公共工作根。
    for name in assets {
        fs::create_dir_all(task.join(name))?;
        fixture_file(&task.join(name).join("keep.ini"), b"user mod")?;
    }
    let change = |action, mode| -> Result<Value, Box<dyn std::error::Error>> {
        let output = dx12_deployment(home, action, ("41", mode))?;
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        Ok(serde_json::from_slice::<Value>(&output.stdout)?["importers"][0].clone())
    };
    let deployment = data.join("3DMigoto/dx12/41");
    // 已有安装和发行缓存时，仍不能把未发布的部署视为可用。
    assert_eq!(mode_checks(home, "dx12")?["deployment"], "missing");
    let saved = profile_reply(home, "save", &json!({"launch":{"migotoEnabled":true,"migotoMode":"dx12"}}))?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    let global = complete(app(home).args(["ui-migoto", "save"]), &[json!({"enabled":true})])?;
    // 两级开关都打开后，启动拒绝必须精确指向缺失的当前模式部署。
    assert!(global.status.success(), "{}", String::from_utf8_lossy(&global.stderr));
    rejected(app(home).args(["ui-game-profile", "launch", GAME]).output()?, "为当前模式部署");

    // 文件名和缓存回执相同不代表 DLL 未被换入，重新核对原字节才可发布。
    fixture_file(&library, b"replaced cache file")?;
    rejected(dx12_deployment(home, "deploy", ("41", "dx12"))?, "SHA-256 不匹配");
    assert!(!deployment.exists());
    fixture_file(&library, &original)?;
    assert_eq!(change("deploy", "dx12")?["dx12Deployments"], json!(["dx12"]));
    assert_eq!(mode_checks(home, "dx12")?["projectbunny"], "verified");
    // 两个真实模式共用原包，但各自保留独立的部署身份和验证结果。
    assert_eq!(change("deploy", "zzmidx12")?["dx12Deployments"], json!(["dx12", "zzmidx12"]));
    assert_eq!(mode_checks(home, "zzmidx12")?["zzmidx12"], "verified");

    // 活动会话先阻止取消，再单独验证旧任务号不是当前模式的删除授权。
    let lease = fs::File::create(data.join(format!("Game/.use-{GAME}")))?;
    flock(&lease, FlockOperation::NonBlockingLockExclusive)?;
    assert_launch_busy(dx12_deployment(home, "undeploy", ("41", "dx12"))?);
    drop(lease);
    rejected(dx12_deployment(home, "undeploy", ("40", "dx12"))?, "任务已改变");
    assert_eq!(change("undeploy", "dx12")?["dx12Deployments"], json!(["zzmidx12"]));
    assert!(!deployment.join("dx12").exists());
    assert_eq!(mode_checks(home, "dx12")?["deployment"], "missing");
    // 另一个模式须继续通过实际预检，不能只在登记表中保留一个名称。
    assert_eq!(mode_checks(home, "zzmidx12")?["zzmidx12"], "verified");
    let cached_dll = fs::read(&library)?;
    let cached_ini = fs::read(&ini)?;
    assert_eq!(cached_dll, original);
    assert_eq!(cached_ini, b"[Loader]\n[Include]\n");
    for name in assets {
        let kept = fs::read(task.join(name).join("keep.ini"))?;
        assert_eq!(kept, b"user mod");
    }
    change("deploy", "dx12")?;
    assert_eq!(mode_checks(home, "dx12")?["projectbunny"], "verified");
    check_disable_boundaries(home, &db, &deployment)?;
    let installed_dll = fs::read(&library)?;
    assert_eq!(installed_dll, original);
    Ok(())
}

fn mode_checks(home: &Path, mode: &str) -> Result<Value, Box<dyn std::error::Error>> {
    // 将不同模式的检查结果按稳定依赖键比较，不绑定报告的展示顺序。
    let output = profile_reply(home, "migoto-check", &json!({"launch":{"migotoMode":mode}}))?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    let reply: Value = serde_json::from_slice(&output.stdout)?;
    Ok(reply["checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| Some((row["id"].as_str()?.to_owned(), row["status"].clone())))
        .collect::<serde_json::Map<_, _>>()
        .into())
}

#[test]
#[ignore = "需要 SSMT4_TEST_XXMI_DIR 指向官方签名的 XXMI 发布夹具"]
fn migoto_signed_dx11_undeploy_preserves_an_edited_file_and_rejects_replacement() -> TestResult {
    // 只有这个用例需要实际签名发布；其余流程保持合成缓存、完全离线。
    let home = tempfile::tempdir()?;
    let home = home.path();
    let (paths, db) = storage(home)?;
    let data = active_path(&paths, "data")?;
    register_source(data, &db)?;
    install(data, &db, ENTRY)?;
    pinned_dx12_fixture(data, &db)?;
    let package = home.join("dx11-package");
    fs::create_dir_all(package.join("Core"))?;
    fixture_file(&package.join("Core/base.ini"), b"[Constants]")?;
    fixture_file(&package.join("d3dx.ini"), b"[Loader]")?;
    let library = std::env::var("SSMT4_TEST_XXMI_DIR")?;
    let configured = db.execute(
        "UPDATE migoto_importer_options SET options=json_set(options,'$.libraryDirectory',?1,'$.packageDirectory',?2) WHERE importer_id='zzmi'",
        (&library, package.to_str().ok_or("夹具路径无效")?),
    );
    configured?;
    let change = |action| dx12_deployment(home, action, ("41", "dx11"));
    let deployed = change("deploy")?;
    assert!(deployed.status.success(), "{}", String::from_utf8_lossy(&deployed.stderr));
    let body = data.join("3DMigoto/41");
    let personal = data.join("Game/41/Mod/DX11/Mods/personal.ini");
    fixture_file(&personal, b"player asset")?;
    let clean = change("undeploy")?;
    assert!(clean.status.success(), "{}", String::from_utf8_lossy(&clean.stderr));
    assert!(!body.exists());
    // 正常撤销之后也必须保留使用者后来加入的独立资源。
    let kept = fs::read(&personal)?;
    assert_eq!(kept, b"player asset");
    let fresh = change("deploy")?;
    assert!(fresh.status.success(), "{}", String::from_utf8_lossy(&fresh.stderr));
    let original = data.join("3DMigoto/original-test-copy");
    // 改名保留原部署的 inode，回执副本只能说明内容相同。
    let moved = fs::rename(&body, &original);
    moved?;
    fs::create_dir(&body)?;
    fs::copy(original.join("deployment.json"), body.join("deployment.json"))?;
    fixture_file(&body.join("notes.txt"), b"not owned")?;
    rejected(change("undeploy")?, "已保留文件");
    let note = fs::read(body.join("notes.txt"))?;
    assert_eq!(note, b"not owned");
    let parked = fs::rename(&body, data.join("3DMigoto/retained-test-copy"));
    parked?;
    let restored = fs::rename(&original, &body);
    restored?;
    // 归还原 inode 后单独改文件，证明正确的目录身份不足以授权删除编辑内容。
    let edit = body.join("Importer/Core/base.ini");
    fixture_file(&edit, b"personal changes")?;
    rejected(change("undeploy")?, "已保留文件");
    let edited = fs::read(&edit)?;
    assert_eq!(edited, b"personal changes");
    Ok(())
}

fn check_disable_boundaries(home: &Path, db: &Connection, deployment: &Path) -> TestResult {
    // 第二个真实模式多出用户文件时，两个开关都必须在清理第一项前停止。
    let note = deployment.join("zzmidx12/personal.ini");
    fixture_file(&note, b"user edit")?;
    let container_note = deployment.join("personal.txt");
    // 根目录的非模式文件证明批量清理不会把整个部署根都当成自己拥有。
    fixture_file(&container_note, b"outside all modes")?;

    let disable_global = || complete(app(home).args(["ui-migoto", "save"]), &[json!({"enabled":false})]);
    let disable_game = || profile_reply(home, "save", &json!({"launch":{"migotoEnabled":false}}));
    for output in [disable_global()?, disable_game()?] {
        rejected(output, "已保留文件");
        assert!(deployment.join("dx12/deployment.json").is_file());
        let retained = fs::read(&note)?;
        assert_eq!(retained, b"user edit");
    }
    fs::remove_file(&note)?;
    let saved = disable_game()?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    assert!(!deployment.join("dx12").exists() && !deployment.join("zzmidx12").exists());
    let deploy = dx12_deployment(home, "deploy", ("41", "dx12"))?;
    assert!(deploy.status.success(), "{}", String::from_utf8_lossy(&deploy.stderr));
    // 测试库在 COMMIT 才违反外键；文件已撤销，数据库回滚不能被报告为全部成功。
    db.execute_batch(
        "CREATE TABLE fixture_parent(id INTEGER PRIMARY KEY);
         CREATE TABLE fixture_child(parent INTEGER REFERENCES fixture_parent(id) DEFERRABLE INITIALLY DEFERRED);
         CREATE TRIGGER fixture_commit AFTER UPDATE OF enabled ON migoto_global
             BEGIN INSERT INTO fixture_child VALUES(-1); END;",
    )?;
    rejected(disable_global()?, "部署清理未完全确认");
    let still_enabled: bool = db.query_row("SELECT enabled FROM migoto_global", [], |row| row.get(0))?;
    assert!(still_enabled && !deployment.join("dx12").exists());
    db.execute_batch("DROP TRIGGER fixture_commit; DROP TABLE fixture_child; DROP TABLE fixture_parent;")?;
    // 解除提交故障后继续保存关闭值；不能以重新部署掩盖部分清理状态。
    let saved = disable_global()?;
    assert!(saved.status.success(), "{}", String::from_utf8_lossy(&saved.stderr));
    let state: Value = serde_json::from_slice(&saved.stdout)?;
    assert_eq!(state["enabled"], false);
    assert!(state["importers"][0]["dx12Deployments"].is_null());
    assert!(!deployment.join("dx12").exists());
    let retained = fs::read(&container_note)?;
    assert_eq!(retained, b"outside all modes");
    Ok(())
}

fn assert_read_only_check(db: &Connection, data: &Path) -> TestResult {
    // 预览会学习最新渠道所需的启动器；预检必须看同一身份但不写入该缓存。
    let state: (bool, bool) = db.query_row(
        "SELECT prefix_launcher IS NULL, NOT EXISTS(SELECT 1 FROM game_launch_profiles WHERE game_id=?1)
            FROM game_installations WHERE game_id=?1",
        [GAME],
        |row| {
            let launcher_uncached = row.get(0)?;
            let profile_unsaved = row.get(1)?;
            Ok((launcher_uncached, profile_unsaved))
        },
    )?;
    assert_eq!(state, (true, true));
    assert!(!data.join("Game/41/Mod").try_exists()?);
    assert!(!data.join("Game/41/ModDX12").try_exists()?);
    Ok(())
}
