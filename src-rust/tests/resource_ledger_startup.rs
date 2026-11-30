//! 启动与资源读者共用持久账本；重建索引只能采用现有发布的正文。

use super::{App, DXVK, INDEX, INDEX_FIXTURE, MODS, PROTON, VKD3D, fixture_bytes, game_resources, relocate, save, success};
use serde_json::Value;
use std::{fs, io};

#[test]
fn normal_startup_and_readers_stop_before_exposing_a_broken_ledger() -> io::Result<()> {
    let app = App::new()?;
    app.status()?;
    let package = app.active("resource/package.toml");
    // 无未完成记录时，重新初始化会掩盖真实数据损坏，应该直接报错。
    // 用户直接改写同一文件，所有读者都须通过持久标志与一致性检查。
    save(&package, "damaged [")?;
    for args in [&[][..], &["storage-bootstrap"], &["resource-update", "status"], &["ui-proton", "remote"]] {
        let output = app.command().args(args).output()?;
        assert!(!output.status.success() && output.stdout.is_empty());
        assert!(String::from_utf8_lossy(&output.stderr).contains("package.toml"));
    }
    assert_eq!(fs::read_to_string(package)?, "damaged [");
    Ok(())
}

#[test]
fn rebuilt_database_adopts_published_resources_and_game_metadata_without_reseeding() -> io::Result<()> {
    let app = App::new()?;
    app.publish_index(10)?;
    save(&app.repo.path().join(PROTON), "# 定制来源\nversion=8\nsources=[]\n")?;
    let commit = game_resources::seed(&app, false)?;
    let before = app.apply(&commit)?["package"].clone();
    // 以已发布的字节为基线，重建后的版本相同也不能掩盖文件内容被改写。
    let manifest = app.active(PROTON);
    let ledger = app.active("resource/package.toml");
    let proton = fixture_bytes(&manifest)?;
    let package = fixture_bytes(&ledger)?;
    let marker = app.active("Game/Example Game/玩家备注");
    save(&marker, "不由安装器管理")?;
    // 只移动隔离 HOME 的测试库，保留原件。重建时游戏登记必须来自已交付的目录。
    let database = app.home.path().join(".SSMT4-Linux/config/ssmt4.sqlite3");
    let original = app.home.path().join("original.sqlite3");
    relocate(&database, &original)?;
    assert_eq!(app.status()?, before);
    let games = success(app.command().args(["resource-update", "games"]).output()?)?;
    assert_eq!(serde_json::from_slice::<Value>(&games)?[0]["id"], "example-game");
    // 名称和版本来自数据库；实际读盘另行验证清单与账本原样保留。
    assert_eq!(fixture_bytes(&manifest)?, proton);
    assert_eq!(fixture_bytes(&ledger)?, package);
    assert_eq!(fs::read_to_string(marker)?, "不由安装器管理");
    assert!(original.is_file() && database.is_file());
    Ok(())
}

#[test]
fn integer_install_adopts_release_baseline_without_rolling_back_or_reenabling_mirrors() -> io::Result<()> {
    let app = App::new()?;
    app.publish_index(3)?;
    save(&app.repo.path().join(MODS), "version=2\n[games]\n")?;
    let old = app.record_snapshot()?;
    app.apply(&old)?;
    // 用户显式停用来源，与旧式索引未登记来源的含义不同。
    save(&app.active(INDEX), "version=3\nsources=[]\n")?;

    let index = INDEX_FIXTURE.replacen("version = 1", "version = \"1.0.0\"", 1);
    save(&app.repo.path().join(INDEX), index)?;
    // 总索引和每个旧子项都需跨过版本分界；只改索引会把子项永久留在旧账本。
    for path in [PROTON, DXVK, VKD3D, MODS] {
        let body = if path == MODS { "[games]" } else { "sources=[]" };
        save(&app.repo.path().join(path), format!("version=\"1.0.0\"\n{body}\n"))?;
    }
    let new = app.record_snapshot()?;
    assert_eq!(app.check()?["available"], true);
    app.apply(&new)?;
    let status = app.status()?;
    for id in ["resource", "Proton", "Dxvk", "Vkd3d", "Mods"] {
        assert_eq!(status["resources"][id], "1.0.0");
    }
    // 用旧提交重启一个更新进程，不能把三段式账本或用户镜像重置回去。
    assert_eq!(app.apply(&old)?["changed"], false);
    assert_eq!(app.status()?, status);
    let active: toml::Table = toml::from_str(&fs::read_to_string(app.active(INDEX))?).map_err(io::Error::other)?;
    assert!(active["sources"].as_array().is_some_and(Vec::is_empty));
    Ok(())
}
