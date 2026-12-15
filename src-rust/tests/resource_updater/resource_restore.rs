//! 固定提交、临时 HOME 与独立 SQLite 验证整树发布，不借助真实用户的数据目录。

use super::{App, DXVK, INDEX, PROTON, VKD3D, fixture_bytes, game_resources, receipt, relocate, save, success};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Output,
};

fn db(app: &App) -> io::Result<Connection> {
    // 绕过回执读取数据库，避免界面预期与存储层的实际阶段不一致。
    let opened = Connection::open(app.home.path().join(".SSMT4-Linux/config/ssmt4.sqlite3"));
    opened.map_err(io::Error::other)
}

fn phase(app: &App) -> io::Result<String> {
    db(app)?.query_row("SELECT phase FROM resource_ledger WHERE id=1", [], |r| r.get::<_, String>(0)).map_err(io::Error::other)
}

fn cached(app: &App, path: &str) -> PathBuf {
    // 恢复凭据留在活动数据卷的缓存里，移开资源树时不会随发布物一起移动。
    app.home.path().join(".SSMT4-Linux/cache/resource").join(path)
}

fn stage_paths(app: &App) -> (PathBuf, PathBuf) {
    (cached(app, ".resource-restore-0123456789abcdef"), cached(app, ".resource-restore-1123456789abcdef"))
}

// 两棵暂存树各有独立 inode 凭据，候选树改名后游戏暂存仍不能随之进入活动目录。
fn record_claim(app: &App, tree: &Path, scratch: &Path) -> io::Result<()> {
    fn directory(path: &Path) -> io::Result<Value> {
        let metadata = path.metadata()?;
        Ok(json!({"name": path.file_name().unwrap().to_str().unwrap(),
            "device": metadata.dev(), "inode": metadata.ino()}))
    }
    let claim = json!({"tree": directory(tree)?, "scratch": directory(scratch)?});
    save(&cached(app, "restore.json"), serde_json::to_vec(&claim)?)
}

fn desktop(app: &App) -> io::Result<Value> {
    // 可恢复性从设置页读取的回执确认，独立于本地账本的阶段字段。
    receipt(app.command().args(["resource-update", "desktop-status"]).output())
}

fn restore(app: &App, commit: &str) -> io::Result<Output> {
    // 让夹具使用真实提交确认，工作树内容不会被当成上游来源。
    app.command().args(["resource-update", "restore-local-git"]).arg(app.repo.path()).arg(commit).output()
}

fn move_away(app: &App) -> io::Result<PathBuf> {
    app.status()?;
    let backup = app.home.path().join("saved-resource");
    relocate(&app.active(""), &backup)?;
    // 桌面可以启动，但不能写回模板或把旧数据库记录展示为磁盘现状。
    success(app.command().arg("storage-bootstrap").output()?)?;
    let report = desktop(app)?;
    assert_eq!(report["missing"], true);
    assert_eq!(PathBuf::from(report["directory"].as_str().unwrap()), app.active(""));
    assert_eq!(report["local"]["resources"], json!({}));
    assert_eq!(report["localGames"], json!({}));
    assert!(!report["sources"].as_array().unwrap().is_empty());
    assert_eq!(phase(app)?, "missing");
    Ok(backup)
}

// 检查失败后重开全新的助手，独立验证没有提前发布的目录项或账本。
fn unchanged_missing(app: &App, commit: &str) -> io::Result<()> {
    let failed = restore(app, commit)?;
    assert!(!failed.status.success() && failed.stdout.is_empty());
    assert_eq!(fs::read_dir(app.active(""))?.count(), 0);
    assert!(!cached(app, "restore.json").try_exists()?);
    for entry in fs::read_dir(cached(app, ""))? {
        assert!(!entry?.file_name().as_encoded_bytes().starts_with(b".resource-restore-"));
    }
    assert_eq!(desktop(app)?["missing"], true);
    assert_eq!(phase(app)?, "missing");
    Ok(())
}

#[test]
fn fresh_unbundled_desktop_can_restore_an_explicit_repository_without_origins() -> io::Result<()> {
    let app = App::new()?;
    fs::remove_dir_all(app.home.path().join("resource"))?;
    let boot = receipt(app.command().arg("storage-bootstrap").output())?;
    assert_eq!(boot["resourceMissing"], true);
    let missing = desktop(&app)?;
    assert_eq!(missing["missing"], true);
    assert_eq!(missing["sources"], json!([]));
    assert_eq!(missing["configuration"], json!(app.home.path().join("resource").join(INDEX)));
    assert_eq!(phase(&app)?, "missing");
    assert_eq!(fs::read_dir(app.active(""))?.count(), 0);
    let remote = app.command().args(["resource-update", "restore"]).output()?;
    assert!(!remote.status.success());
    assert!(String::from_utf8_lossy(&remote.stderr).contains("配置资源来源"));

    // 没有 sources 的历史索引仍能从显式指定的提交完整恢复，活动索引保持原文。
    app.publish_index(1)?;
    let commit = app.record_snapshot()?;
    let restored = receipt(restore(&app, &commit))?;
    assert_eq!(restored["commit"], commit);
    assert_eq!(phase(&app)?, "ready");
    assert_eq!(fs::read_to_string(app.active(INDEX))?, "version = 1\n");
    assert_eq!(desktop(&app)?["sources"], json!([]));
    assert_eq!(receipt(app.command().args(["ui-version", "read"]).output())?["sources"], json!([]));
    // 无默认镜像时，后续显式更新也不凭空增加下载来源。
    app.publish_index(2)?;
    let commit = app.record_snapshot()?;
    app.apply(&commit)?;
    assert_eq!(fs::read_to_string(app.active(INDEX))?, "version = 2\n");
    Ok(())
}

#[test]
fn full_restore_fetches_same_versions_and_only_commits_valid_game_data() -> io::Result<()> {
    let app = App::new()?;
    let before = app.status()?;
    let backup = move_away(&app)?;
    // 总索引与子清单全都保持分发版号，正文注释则证明实际取自 Git 提交。
    let index = format!("version={}\n# restored index\n", before["resources"]["resource"]);
    save(&app.repo.path().join(INDEX), &index)?;
    let proton = format!("version={}\nsources=[]\n# restored child\n", before["resources"]["Proton"]);
    save(&app.repo.path().join(PROTON), &proton)?;
    save(&app.repo.path().join(DXVK), "version=1\nsources=1")?;
    // 首次失败位于镜像清单，独立于下一轮触发的游戏媒体验证。
    let bad_manifest = game_resources::seed(&app, true)?;
    unchanged_missing(&app, &bad_manifest)?;
    // 普通清单成功后，最后一个游戏媒体摘要不匹配仍不能发布任一文件。
    save(&app.repo.path().join(DXVK), "version=1\nsources=[]\n# restored DXVK")?;
    let bad_game = app.record_snapshot()?;
    unchanged_missing(&app, &bad_game)?;
    let commit = game_resources::seed(&app, false)?;
    save(&app.repo.path().join(PROTON), "broken working tree")?;
    // 损坏的旧事务即使不能重放，也不能妨碍用户显式从可信提交恢复全树。
    let publication = cached(&app, "publication.json");
    save(&publication, b"{not-valid-json")?;
    let receipt: Value = serde_json::from_slice(&success(restore(&app, &commit)?)?)?;
    assert_eq!(receipt["commit"], commit);
    assert_eq!(receipt["package"], before);
    assert_eq!(phase(&app)?, "ready");
    assert!(!publication.try_exists()?);
    assert!(!cached(&app, "restore.json").try_exists()?);
    let status = desktop(&app)?;
    assert_ne!(status["missing"], true);
    assert_eq!(status["localGames"], json!({"Example Game":7}));
    assert_eq!(fs::read_to_string(app.active(PROTON))?, proton);
    assert_eq!(fs::read_to_string(app.active(INDEX))?, index);
    // 未改动的清单和游戏媒体分别来自两条下载路径，两者都应与仓库原文一致。
    for path in [VKD3D, "Game/Example Game/bg.png"] {
        let local = fs::read(app.active(path))?;
        let remote = fs::read(app.repo.path().join(path))?;
        assert_eq!(local, remote, "恢复的 {path} 字节不一致");
    }
    let original = fs::read(backup.join(PROTON))?;
    assert_ne!(original, proton.as_bytes());
    Ok(())
}

#[test]
fn stale_restore_request_never_replaces_returned_files() -> io::Result<()> {
    let app = App::new()?;
    let backup = move_away(&app)?;
    let unknown = app.active("my-file");
    save(&unknown, "keep it")?;
    let failed = restore(&app, "nonexistent")?;
    // 先检查本机目录，不能以找不到 Git 引用掩盖覆盖冲突。
    assert!(!failed.status.success());
    assert!(String::from_utf8_lossy(&failed.stderr).contains("非空"));
    let retained = fs::read(&unknown)?;
    assert_eq!(retained, b"keep it");
    assert_eq!(phase(&app)?, "missing");
    fs::remove_file(unknown)?;
    // 放回完整目录后，过期按钮不会再解析 Git 引用或改写任何文件。
    relocate(&backup, &app.active(""))?;
    let stale = restore(&app, "nonexistent")?;
    assert!(String::from_utf8_lossy(&stale.stderr).contains("已就绪"));
    assert_eq!(phase(&app)?, "ready");
    Ok(())
}

#[test]
fn partially_returned_game_stays_missing_until_all_delivered_bytes_match() -> io::Result<()> {
    let app = App::new()?;
    let commit = game_resources::seed(&app, false)?;
    app.apply(&commit)?;
    // 归还的是同一发布提交；只改变一个媒体文件以隔离内容校验。
    let backup = move_away(&app)?;
    let media = "Game/Example Game/bg.png";
    let bytes = fs::read(backup.join(media))?;
    // 索引与账本都还在，但同名媒体的内容不同，不能登记这一套还原数据。
    save(&backup.join(media), b"wrong image")?;
    relocate(&backup, &app.active(""))?;
    let partial = desktop(&app)?;
    assert_eq!(partial["missing"], true);
    assert_eq!(partial["localGames"], json!({}));
    assert_eq!(phase(&app)?, "missing");
    // 同版本数据一补齐，离线重检就应完成游戏登记，不需要动上游。
    save(&app.active(media), bytes)?;
    let complete = desktop(&app)?;
    assert_eq!(complete["localGames"], json!({"Example Game":7}));
    assert_eq!(phase(&app)?, "ready");
    Ok(())
}

#[test]
fn legacy_source_without_tree_explains_why_full_recovery_is_unavailable() -> io::Result<()> {
    let app = App::new()?;
    move_away(&app)?;
    // 在测试程序的分发目录配置旧式镜像；无须联系其地址就能知道它不支持发现游戏。
    let catalog = app.home.path().join("resource").join(INDEX);
    fs::create_dir_all(catalog.parent().unwrap())?;
    save(
        &catalog,
        "version=1\nfiles=[]\n[[sources]]\nid='legacy'\nname='Legacy'\ncommit_url='https://example.invalid/head'\ncommit_pointer='/sha'\nfile_url='https://example.invalid/{commit}/{path}'",
    )?;
    let missing = desktop(&app)?;
    assert_eq!(missing["sources"][0]["id"], "legacy");
    // 能用于普通更新的来源仍可展示，但整树恢复应给出修正配置的理由。
    let result = app.command().args(["resource-update", "restore", "legacy"]).output()?;
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("tree_url"));
    assert_eq!(phase(&app)?, "missing");
    Ok(())
}

#[test]
fn retry_reaps_only_the_cache_owned_interrupted_stage() -> io::Result<()> {
    let app = App::new()?;
    let before = app.status()?;
    move_away(&app)?;
    // 模拟进程已在缓存区暂存树内写了一部分，随后在发布 rename 之前被终止。
    let (owned, scratch) = stage_paths(&app);
    let unrelated = cached(&app, ".resource-restore-abcdef0123456789");
    // 用户目录刻意共享暂存前缀，回收方只能比较由本次租约记录的对象。
    fs::create_dir(&owned)?;
    fs::create_dir(&scratch)?;
    fs::create_dir(&unrelated)?;
    save(&owned.join("partial"), "incomplete")?;
    save(&scratch.join("game-download"), "unfinished")?;
    save(&unrelated.join("user-file"), "preserve")?;
    record_claim(&app, &owned, &scratch)?;
    // 显式索引也必须全文恢复，不能把提交中未登记的其他一级目录混进来。
    save(&app.repo.path().join(INDEX), "version=1\nfiles=['Dxvk/sources.toml']\n")?;
    let commit = app.record_snapshot()?;
    success(restore(&app, &commit)?)?;
    for path in [owned, scratch] {
        assert!(!path.try_exists()?, "未回收租约目录 {}", path.display());
    }
    assert!(!cached(&app, "restore.json").try_exists()?);
    // 仅有相同前缀并不能证明所有权，保留下来的必须仍是原字节。
    let preserved = fs::read(unrelated.join("user-file"))?;
    assert_eq!(preserved, b"preserve");
    assert!(!app.active(PROTON).try_exists()?);
    assert_eq!(app.status()?["resources"], json!({"resource":1,"Dxvk":1,"Runtime":before["resources"]["Runtime"]}));
    Ok(())
}

#[test]
fn reopening_after_restore_rename_clears_claim_without_following_replacements() -> io::Result<()> {
    let app = App::new()?;
    let backup = move_away(&app)?;
    let (tree, scratch) = stage_paths(&app);
    relocate(&backup, &tree)?;
    fs::create_dir(&scratch)?;
    record_claim(&app, &tree, &scratch)?;
    // 活动根已换名，但进程在删除私有缓存、结清租约及转到 ready 前崩溃。
    relocate(&tree, &app.active(""))?;
    // 原候选树的名字被新目录复用，租约中的 inode 不再匹配。
    fs::create_dir(&tree)?;
    save(&tree.join("user-file"), "keep directory")?;
    let outside = app.home.path().join("user-directory");
    fs::create_dir(&outside)?;
    save(&outside.join("user-file"), "keep target")?;
    fs::remove_dir(&scratch)?;
    // 第二份凭据如今指向链接：连同链接本身和外部目标都不得删改。
    std::os::unix::fs::symlink(&outside, &scratch)?;
    assert_ne!(desktop(&app)?["missing"], true);
    assert_eq!(phase(&app)?, "ready");
    assert!(!cached(&app, "restore.json").try_exists()?);
    assert_eq!(fixture_bytes(&tree.join("user-file"))?, b"keep directory");
    assert!(scratch.symlink_metadata()?.is_symlink());
    assert_eq!(fixture_bytes(&outside.join("user-file"))?, b"keep target");
    Ok(())
}
