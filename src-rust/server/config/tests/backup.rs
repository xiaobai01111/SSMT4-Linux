//! 备份和恢复必须各自保护目标文件，包括错放的备份、原件损坏和暂存写入失败。

use super::*;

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
    let restored = fs::read_to_string(fixture.global())?;
    assert_eq!(restored, text);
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
    let path = game.path(&fixture.0.root)?;
    let backup = path.with_extension("bak");
    let legacy = "version=1\ngame_id=B\ndirectory=/old\nextra=  x  \n";
    seed(&path, legacy)?;
    fixture.0.backup(game)?;
    // 原件消失后，恢复不能走“缺失文件取默认值”的加载路径。
    fs::remove_file(&path)?;
    let restored = fixture.0.restore(game)?;
    assert_eq!(restored[INSTALL_DIR], "/old");
    assert_eq!(restored["extra"], "  x  ");
    let current = fs::read_to_string(&path)?;
    assert!(current.starts_with("version=2\n"));
    assert_eq!(fs::read_to_string(backup)?, legacy);
    Ok(())
}

/// 损坏的源不能覆盖最后的有效备份；缺失、损坏或归属不符的备份不能覆盖现行设置。
#[test]
fn invalid_sources_leave_the_destination_intact() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let scope = Scope::Game("A");
    let path = scope.path(&config.root)?;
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

/// 备份槽与正式文件各自可能写入失败，两种故障都不能覆盖已有数据。
#[test]
fn failed_publication_preserves_both_backup_and_live_file() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let scope = Scope::Global;
    let first = config.load(scope)?;
    config.backup(scope)?;
    let path = fixture.global();
    let backup = path.with_extension("bak");
    let original_backup = fs::read_to_string(&backup)?;
    let current = config.save(scope, |fields| {
        fields.insert(LANGUAGE.into(), "it".into());
    })?;
    let stage = backup.with_added_extension("tmp");
    fs::create_dir(&stage)?;
    assert!(config.backup(scope).is_err());
    assert_eq!(fs::read_to_string(&backup)?, original_backup);
    fs::remove_dir(stage)?;
    // 这次故障发生在恢复的提交点，备份本身应始终可读。
    let stage = path.with_added_extension("tmp");
    fs::create_dir(&stage)?;
    assert!(config.restore(scope).is_err());
    assert_eq!(config.load(scope)?, current);
    fs::remove_dir(stage)?;
    assert_eq!(config.restore(scope)?, first);
    Ok(())
}

/// 游戏文件被替换成指向全局配置的链接时，备份应拒绝读取，恢复只能替换链接本身。
#[test]
fn a_linked_live_file_cannot_overwrite_another_scope() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let config = &fixture.0;
    let global = config.load(Scope::Global)?;
    let global_inode = fs::metadata(fixture.global())?.ino();
    let game = Scope::Game("linked");
    let saved = config.load(game)?;
    config.backup(game)?;
    let path = game.path(&config.root)?;
    fs::remove_file(&path)?;
    std::os::unix::fs::symlink(fixture.global(), &path)?;
    assert!(config.backup(game).is_err());
    assert_eq!(config.restore(game)?, saved);
    assert!(fs::symlink_metadata(&path)?.is_file());
    assert_eq!(config.load(Scope::Global)?, global);
    // 全局配置即使被相同内容替换，inode 的变化也能暴露这次跨作用域写入。
    assert_eq!(fs::metadata(fixture.global())?.ino(), global_inode);
    Ok(())
}

/// 在临时文件写完后制造 rename 失败，既要清理暂存内容，也要保留预先存在的目标。
#[test]
fn failed_rename_cleans_the_stage_and_allows_a_new_backup() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let scope = Scope::Global;
    fixture.0.load(scope)?;
    let backup = fixture.global().with_extension("bak");
    fs::create_dir(&backup)?;
    assert!(fixture.0.backup(scope).is_err());
    assert!(backup.is_dir());
    assert!(!backup.with_added_extension("tmp").try_exists()?);
    fs::remove_dir(&backup)?;
    fixture.0.backup(scope)?;
    assert!(backup.is_file());
    Ok(())
}
