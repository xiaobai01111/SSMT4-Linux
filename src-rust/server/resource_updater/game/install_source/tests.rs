//! 通过真实账本与交付目录验证安装授权，不伪造 SQLite 登记。

use super::super::launcher_installer::INSTALLER_SPEC;
use super::*;
use crate::server::resource_updater::{
    game::{adopt, worktree_versions},
    tests::{installation, reopen, seed_bundle},
};
use serde_json::json;
use std::fs;

// 启动器清单单独列入交付包，普通游戏索引不必引用它。
const CONFIG: &[u8] =
    b"type='game'\nid='test'\ngame='Test'\nversion='1.0.2'\n[entrypoints]\ncatalog='manifests/index.json'\nicon='icon.png'\n\
    [channels.studio.prefix_launcher]\nname='Studio'\npath='Program Files/Studio/Hub.exe'\ninstaller='manifests/launchers/studio.json'\n";
const INDEX: &[u8] = br#"{"schema":2,"type":"game-install","gameId":"test","releases":[]}"#;
const TARGET: &str = "manifests/releases/hd.json";
const INSTALLER: &str = "manifests/launchers/studio.json";

fn save(dir: &Path, path: &str, body: &[u8]) -> io::Result<()> {
    let target = dir.join(path);
    let result = fs::write(&target, body);
    result.map_err(|e| io::Error::new(e.kind(), format!("写入测试资源 {}：{e}", target.display())))
}

// 合法的发布者 JSON 也不能伪装成授权目标。
fn install_fixture(dir: &Path) -> io::Result<()> {
    fixture_with_targets(dir, INDEX, &[(TARGET, b"[]")])
}

fn fixture_with_targets(dir: &Path, index: &[u8], targets: &[(&str, &[u8])]) -> io::Result<()> {
    fs::create_dir_all(dir.join("manifests/releases"))?;
    fs::create_dir_all(dir.join("manifests/launchers"))?;
    // 交付单哈希实际写入的字节，以便篡改只发生在登记之后。
    let mut files = Vec::new();
    for (path, bytes) in [
        ("sources.toml", CONFIG),
        ("icon.png", b"\x89PNG\r\n\x1a\n".as_slice()),
        (CATALOG, index),
        (INSTALLER, INSTALLER_SPEC),
        ("manifests/publisher.json", b"[]".as_slice()),
    ]
    .into_iter()
    .chain(targets.iter().copied())
    {
        save(dir, path, bytes)?;
        files.push(json!({"path":path, "size":bytes.len(), "sha256":model::digest(bytes)}));
    }
    let descriptor = json!({"schema":1, "id":"test", "type":"game", "files":files});
    save(dir, DESCRIPTOR, &serde_json::to_vec(&descriptor)?)
}

#[test]
fn worktree_versions_read_current_files_without_updating_registration() -> io::Result<()> {
    let (temp, root) = installation()?;
    let mut active = reopen(&root)?;
    // 先登记生产包，再把同一游戏放入工作树，优先级才不依赖缺省回退。
    install_fixture(&root.join("Game/生产"))?;
    adopt(&mut active)?;

    let checkout = temp.path().join("checkout");
    seed_bundle(&checkout)?;
    let dir = checkout.join("Game/测试");
    install_fixture(&dir)?;
    let registration = InstallRegistration::load(Disk::worktree(&checkout, None)?, &mut active.db, "test")?;
    let source = InstallSource::from_registration(registration, "test")?;
    assert_eq!(source.folder, "测试");
    assert_eq!(source.catalog()?, INDEX);
    drop(source);

    let mut store = Store::from_parts(Disk::worktree(&checkout, None)?, active.db, &checkout)?;
    let config = std::str::from_utf8(CONFIG).unwrap().replace("'1.0.2'", "3");
    save(&dir, "sources.toml", config.as_bytes())?;

    let versions = worktree_versions(&store)?;
    let observed = versions.get("测试");
    assert_eq!(observed, Some(&json!(3)));
    // 库中保持生产登记，工作树的当前内容只用在本次开发查询。
    let registered = serde_json::to_value(registry::versions(&mut store.db)?)?;
    assert_eq!(registered, json!({"生产": "1.0.2"}));

    // 同一标识出现两次时拒绝，不能由目录遍历顺序决定胜者。
    let duplicate = checkout.join("Game/重复");
    install_fixture(&duplicate)?;
    assert_eq!(worktree_versions(&store).unwrap_err().kind(), io::ErrorKind::InvalidData);
    fs::remove_dir_all(duplicate)?;
    // 移走工作树入口后不能借生产登记伪装成当前工作树版本。
    fs::remove_file(dir.join("sources.toml"))?;
    assert_eq!(worktree_versions(&store).unwrap_err().kind(), io::ErrorKind::NotFound);
    Ok(())
}

#[test]
fn references_require_both_index_and_delivery_proof() -> io::Result<()> {
    let (_temp, root) = installation()?;
    let mut store = reopen(&root)?;
    let dir = root.join("Game/安装 测试");
    install_fixture(&dir)?;
    // 登记走真实的扫描与数据库事务，而不是直接向 registry 写测试行。
    adopt(&mut store)?;
    let Store { disk, mut db, .. } = store;
    let registration = InstallRegistration::load(disk, &mut db, "test")?;
    // 后续读取只能借固定的目录租约，不能依赖打开的数据库。
    drop(db);
    let source = InstallSource::from_registration(registration, "test")?;
    assert_eq!(source.folder, "安装 测试");
    assert_eq!(source.catalog()?, INDEX);
    let sha = model::digest(b"[]");
    assert_eq!(source.target(TARGET, &sha)?, b"[]");
    assert!(source.check_target(TARGET, &model::digest(b"{}")).is_err());
    assert!(source.check_target("manifests/publisher.json", &sha).is_err());
    assert!(source.check_target("manifests/releases/../publisher.json", &sha).is_err());
    // 手工篡改正文，即使长度没变也不能取得旧交付单的授权；检查引用不读正文。
    save(&dir, TARGET, b"{}")?;
    source.check_target(TARGET, &sha)?;
    assert!(source.target(TARGET, &sha).is_err());
    // 合法命名的松散文件也不能补齐交付授权。
    let extra = "manifests/releases/extra.json";
    save(&dir, extra, b"[]")?;
    assert!(source.check_target(extra, &sha).is_err());
    Ok(())
}

#[test]
fn import_resolves_verified_targets_without_guessing_or_launching_the_installer() -> io::Result<()> {
    use crate::server::game_install::manifest::import_entry;
    let (_temp, root) = installation()?;
    let mut store = reopen(&root)?;
    let dir = root.join("Game/测试");
    // 同一普通渠道有两个真实入口，不能选其中一个充当默认项。
    let mut releases = Vec::new();
    let mut targets = Vec::new();
    for (channel, quality, entry, install) in [
        ("retail", "hd", "Client/Game.exe", json!({"kind":"files"})),
        ("retail", "sd", "Legacy/Game.exe", json!({"kind":"files"})),
        (
            "studio",
            "",
            "Launcher.exe",
            json!({
                "kind":"installer", "setup":"setup.exe", "entrySha256":"a".repeat(64), "prefixEntry":"Program Files/Studio/Hub.exe"
            }),
        ),
        ("public", "", "Client/Binaries/Game.exe", json!({"kind":"files"})),
    ] {
        // 发布摘要绑定原始目标字节，入口解析必须经过与下载相同的交付验证。
        let selection = json!({"channel":channel, "quality":quality, "version":"1"});
        let target = json!({
            "schema":1, "type":"game-install-target", "gameId":"test", "selection":selection, "entry":entry, "assets":[], "install":install
        });
        let bytes = serde_json::to_vec(&target)?;
        let path = format!("manifests/releases/{channel}-{quality}.json");
        releases.push(json!({"selection":selection, "path":path, "sha256":model::digest(&bytes)}));
        targets.push((path, bytes));
    }
    let index = json!({"schema":2,"type":"game-install","gameId":"test","releases":releases});
    let target_bytes: Vec<_> = targets.iter().map(|(path, bytes)| (path.as_str(), bytes.as_slice())).collect();
    fixture_with_targets(&dir, &serde_json::to_vec(&index)?, &target_bytes)?;
    adopt(&mut store)?;
    let Store { disk, mut db, .. } = store;
    let registration = InstallRegistration::load(disk, &mut db, "test")?;
    let source = InstallSource::from_registration(registration, "test")?;
    let code = |channel, entry| {
        let error = import_entry(&source, "test", (channel, entry)).unwrap_err();
        crate::UiIssue::from_io(&error).map(|issue| issue.code)
    };
    // 自动值不能回落到别的渠道；手动路径也不能绕过官方启动器。
    assert_eq!(import_entry(&source, "test", ("public", ""))?, "Client/Binaries/Game.exe");
    assert_eq!(code("retail", ""), Some("GAME_IMPORT_ENTRY_REQUIRED"));
    // 手动值不依赖画质选择，但仍按 Windows 入口规则检查。
    assert_eq!(import_entry(&source, "test", ("retail", "Fixed/Game.EXE"))?, "Fixed/Game.EXE");
    assert_eq!(code("studio", ""), Some("GAME_IMPORT_LAUNCHER_REQUIRED"));
    assert_eq!(code("studio", "Game.exe"), Some("GAME_IMPORT_LAUNCHER_REQUIRED"));
    assert!(import_entry(&source, "test", ("", "Fixed/Game.exe")).is_err());
    assert!(import_entry(&source, "test", ("retail", "Client/../Game.exe")).is_err());
    Ok(())
}

#[test]
fn prefix_launcher_installer_requires_verified_channel_member() -> io::Result<()> {
    let (_temp, root) = installation()?;
    let mut store = reopen(&root)?;
    let dir = root.join("Game/Studio");
    install_fixture(&dir)?;
    adopt(&mut store)?;
    let Store { disk, mut db, .. } = store;
    let registration = InstallRegistration::load(disk, &mut db, "test")?;
    let source = InstallSource::from_registration(registration, "test")?;
    // 未声明启动器的渠道不能借用同一包内其他渠道的安装器。
    assert!(source.prefix_launcher_installer("public").is_err());
    let installer = source.prefix_launcher_installer("studio")?;
    assert_eq!(installer.filename, "StudioInstaller.exe");
    assert_eq!(installer.size, 7);
    assert_eq!(installer.url, "https://example.test/setup?public=1");
    assert_eq!(installer.sha256, "a".repeat(64));
    // 保留已授权的路径，只改其中的内容，验证读取时重新核对摘要。
    let fake = String::from_utf8_lossy(INSTALLER_SPEC).replace("StudioInstaller.exe", "ForgedInstaller.exe");
    save(&dir, INSTALLER, fake.as_bytes())?;
    assert!(source.prefix_launcher_installer("studio").is_err());
    Ok(())
}
