//! 备份和恢复必须各自保护目标文件，包括错放的备份、原件损坏和发布失败。

use super::*;
use std::{collections::BTreeSet, ffi::OsString};

/// 现行版本保留原始换行和排版；原件损坏时仍能从备份恢复，其他作用域保持独立。
#[test]
fn restores_exact_global_bytes_and_separate_game_settings() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    // CRLF、空行和值两端的空格能检出恢复时意外发生的重新序列化。
    let text = "version=2\r\n\r\nopaque= original = \r\nlanguage=fr\r\n";
    seed(&fixture.global(), text)?;
    let game = Scope::Game("A");
    // 第二次成功备份应取代第一次；恢复时要读回最近保存的安装目录。
    config.load(game)?;
    config.backup(game)?;
    let saved_game = config.save(game, |fields| {
        fields.insert(INSTALL_DIR.into(), "/old".into());
    })?;
    config.backup(game)?;
    config.backup(Scope::Global)?;
    config.save(game, |fields| {
        fields.insert(INSTALL_DIR.into(), "/new".into());
    })?;
    seed(&fixture.global(), "broken")?;
    assert_eq!(config.restore(Scope::Global)?[LANGUAGE], "fr");
    assert_bytes(&fixture.global(), text.as_bytes())?;
    // 先恢复全局再恢复游戏，中间读取一次才能观察到是否误改了游戏配置。
    assert_eq!(config.load(game)?[INSTALL_DIR], "/new");
    assert_eq!(config.restore(game)?, saved_game);
    Ok(())
}

/// 旧备份保留 v1 原文；删除正式文件后依旧可恢复为 v2，扩展键也要保留。
#[test]
fn preserves_a_legacy_backup_and_upgrades_only_the_restored_file() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let game = Scope::Game("B");
    fs::create_dir(fixture.0.root.join("games"))?;
    let path = fixture.0.root.join("games/B.conf");
    let legacy = "version=1\ngame_id=B\ndirectory=/old\nextra=  x  \n";
    seed(&path, legacy)?;
    fixture.0.backup(game)?;
    // 原件消失后，恢复不能走“缺失文件取默认值”的加载路径。
    fs::remove_file(&path)?;
    let restored = fixture.0.restore(game)?;
    assert_eq!(restored[INSTALL_DIR], "/old");
    assert_eq!(restored["extra"], "  x  ");
    let current = fs::read_to_string(&path)?;
    assert!(current.starts_with("version = 3\n"));
    assert_bytes(&path.with_extension("bak"), legacy.as_bytes())?;
    Ok(())
}

/// 损坏的源不能覆盖最后的有效备份；缺失、损坏或归属不符的备份不能覆盖现行设置。
#[test]
fn invalid_sources_leave_the_destination_intact() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let scope = Scope::Game("A");
    let path = config.root.join("games/A.conf");
    let backup = path.with_extension("bak");
    assert_eq!(config.backup(scope).unwrap_err().kind(), io::ErrorKind::NotFound);
    let active = config.load(scope)?;
    // 正式文件已存在也不代表曾做过备份，恢复应明确报告备份缺失。
    assert_eq!(config.restore(scope).unwrap_err().kind(), io::ErrorKind::NotFound);
    config.backup(scope)?;
    let good = fs::read_to_string(&backup)?;
    seed(&path, "broken")?;
    assert!(config.backup(scope).is_err());
    assert_eq!(fs::read_to_string(&backup)?, good);
    seed(&path, &good)?;
    // 逐一检查格式、作用域及旧版本字段的有效性。
    for bad in ["bad", "version=2\n", "version=2\ngame_id=B\n", "version=1\ngame_id=A\ndirectory=relative\n"] {
        seed(&backup, bad)?;
        let error = config.restore(scope).unwrap_err();
        assert!(error.to_string().contains("游戏配置备份"));
        assert!(!error.to_string().contains("A.bak"));
        assert_eq!(config.load(scope)?, active);
    }
    Ok(())
}

#[test]
// 同样的旧暂存名碰撞分别覆盖备份和恢复；两个方向都不能覆盖无关文件。
fn backup_and_restore_leave_colliding_siblings_untouched() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let scope = Scope::Global;
    let path = fixture.global();
    let backup = path.with_extension("bak");
    with_colliding_siblings(&backup, |value| {
        let original = format!("version=2\r\nlanguage=it\r\nopaque= {value} \r\n");
        seed(&path, &original)?;
        let live_inode = fs::metadata(&path)?.ino();
        config.backup(scope)?;
        assert_eq!(fs::read_to_string(&path)?, original);
        assert_eq!(fs::metadata(&path)?.ino(), live_inode);
        assert_eq!(fs::read_to_string(&backup)?, original);
        assert_ne!(fs::metadata(&backup)?.ino(), live_inode);
        Ok(())
    })?;

    let original = fs::read_to_string(&backup)?;
    let backup_inode = fs::metadata(&backup)?.ino();
    with_colliding_siblings(&path, |_| {
        seed(&path, "broken")?;
        assert_eq!(config.restore(scope)?[LANGUAGE], "it");
        assert_eq!(fs::read_to_string(&path)?, original);
        assert_eq!(fs::read_to_string(&backup)?, original);
        assert_eq!(fs::metadata(&backup)?.ino(), backup_inode);
        assert_ne!(fs::metadata(&path)?.ino(), backup_inode);
        Ok(())
    })
}

/// 游戏文件被替换成指向全局配置的链接时，备份应拒绝读取，恢复只能替换链接本身。
#[test]
fn a_linked_live_file_cannot_overwrite_another_scope() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let (global, (global_bytes, global_inode)) = (config.load(Scope::Global)?, file_revision(&fixture.global())?);
    // 对照文件既用于链接目标，又独立于待恢复的游戏内容。
    let game = Scope::Game("linked");
    let saved = config.load(game)?;
    config.backup(game)?;
    let path = config.root.join("games/linked.conf");
    fs::remove_file(&path)?;
    symlink(fixture.global(), &path)?;
    assert!(config.backup(game).is_err());
    assert_eq!(config.restore(game)?, saved);
    assert!(fs::symlink_metadata(&path)?.is_file());
    assert_eq!(config.load(Scope::Global)?, global);
    // 全局配置即使被相同内容替换，inode 的变化也能暴露这次跨作用域写入。
    assert_unchanged(&fixture.global(), (&global_bytes, global_inode))?;
    Ok(())
}

/// 备份与还原均应在发布前拒绝非文件目标，原目录和内容不能被改动。
fn blocked_by_directory(path: &Path, publish: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    fs::create_dir(path)?;
    let marker = path.join("keep");
    seed(&marker, "unrelated")?;
    let inode = fs::symlink_metadata(path)?.ino();
    let before = sibling_names(path)?;
    assert_eq!(publish().unwrap_err().kind(), io::ErrorKind::InvalidInput);
    let retained = fs::symlink_metadata(path)?;
    assert!(retained.is_dir());
    assert_eq!(retained.ino(), inode);
    assert_eq!(fs::read_to_string(&marker)?, "unrelated");
    // 私有暂存名不固定，检查整个父目录是否留下了新条目。
    assert_eq!(sibling_names(path)?, before);
    fs::remove_file(marker)?;
    fs::remove_dir(path)
}

fn sibling_names(path: &Path) -> io::Result<BTreeSet<OsString>> {
    fs::read_dir(path.parent().unwrap())?.map(|entry| entry.map(|entry| entry.file_name())).collect()
}

// 拒绝目录目标后，同一个源仍能完成发布，不需重新生成或升级备份。
#[test]
fn failed_publication_preserves_source_and_destination_and_allows_retry() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let scope = Scope::Global;
    let live = fixture.global();
    let backup = live.with_extension("bak");
    let legacy = "version=1\nlocale=it\n";
    seed(&live, legacy)?;
    let live_inode = fs::metadata(&live)?.ino();
    blocked_by_directory(&backup, || config.backup(scope))?;
    assert_unchanged(&live, (legacy.as_bytes(), live_inode))?;

    config.backup(scope)?;
    let backup_inode = fs::metadata(&backup)?.ino();
    fs::remove_file(&live)?;
    blocked_by_directory(&live, || config.restore(scope).map(drop))?;
    assert_eq!(fs::read_to_string(&backup)?, legacy);
    assert_eq!(fs::metadata(&backup)?.ino(), backup_inode);
    assert_eq!(config.restore(scope)?[LANGUAGE], "it");
    Ok(())
}
