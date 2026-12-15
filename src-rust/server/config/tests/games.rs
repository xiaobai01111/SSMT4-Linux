//! 使用磁盘文件验证作用域隔离，包括复制错文件和目录符号链接的情况。

use super::*;
use std::{os::unix::fs::symlink, sync::Barrier, thread};

/// 全局、两个不同游戏可以使用同名字段，后一次保存只影响所选作用域。
#[test]
fn scopes_round_trip_independently() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let scopes = [(Scope::Global, "全局"), (Scope::Game("原神"), "甲"), (Scope::Game("原神.test"), "乙")];
    for (scope, value) in scopes {
        fixture.0.save(scope, |fields| {
            fields.insert("label".into(), value.into());
        })?;
    }
    for (scope, value) in scopes {
        assert_eq!(fixture.0.load(scope)?["label"], value);
    }
    let wrong_game = fixture.0.root.join("games/原神.test.conf");
    // 文件名仍属于乙，复制甲的字节后必须报告文件头冲突。
    fs::copy(fixture.0.root.join("games/原神.conf"), &wrong_game)?;
    let error = fixture.0.load(Scope::Game("原神.test")).unwrap_err();
    assert!(error.to_string().contains("配置归属不符"));
    Ok(())
}

/// 特殊标识和指向其他位置的目录必须在创建任何游戏文件之前报错。
#[test]
fn invalid_names_and_linked_directories_cannot_redirect_edits() -> io::Result<()> {
    let fixture = Fixture::new()?;
    for id in ["", " ", ".", "..", "../global", "/abs", "a/b", "a/", "a\\b", "x\ny"] {
        let error = fixture.0.load(Scope::Game(id)).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput, "{id:?}");
        assert_eq!(Config::validate(Scope::Game(id), &Settings::new()).unwrap_err().kind(), error.kind());
    }
    let games = fixture.0.root.join("games");
    // 若目录链接被跟随，游戏 global 会写到全局配置的位置。
    symlink(&fixture.0.root, &games)?;
    assert!(fixture.0.load(Scope::Game("global")).is_err());
    assert!(!fixture.global().exists());
    Ok(())
}

#[test]
fn profile_migration_ignores_missing_game_config() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let mut stored = false;
    fixture.0.migrate_profile("new", |old| {
        assert_eq!(old, None);
        stored = true;
        Ok(true)
    })?;
    assert!(stored);
    assert!(!fixture.0.root.join("games").try_exists()?);
    Ok(())
}

#[test]
fn conflicting_patch_leaves_legacy_profile_for_next_read() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let games = fixture.0.root.join("games");
    fs::create_dir(&games)?;
    let path = games.join("demo.conf");
    let original = b"version=2\ngame_id=demo\ncustom=keep\nprofile_json={}\n";
    seed(&path, original)?;
    let inode = fs::metadata(&path)?.ino();
    // 冲突回执本身可以成功送达，但旧配置既不能被替换也不能丢失迁移字段。
    fixture.0.migrate_profile("demo", |old| {
        assert_eq!(old, Some("{}"));
        Ok(false)
    })?;
    assert_unchanged(&path, (original, inode))
}

/// 两个独立的管理器同时改同一文件的不同字段，验证读改写期间一直持有目录锁。
#[test]
fn concurrent_edits_keep_both_changes() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let barrier = Barrier::new(2);
    let apply = |key: &str| {
        // 每个管理器各自打开文件描述符；屏障让两个读改写操作从同一点竞争。
        let config = Fixture::reopen(fixture.0.root.clone())?;
        barrier.wait();
        config.save(Scope::Game("shared"), |fields| {
            fields.insert(key.into(), key.into());
        })
    };
    thread::scope(|threads| -> io::Result<()> {
        let first = threads.spawn(|| apply("first"));
        apply("second")?;
        first.join().expect("配置写入线程异常")?;
        Ok(())
    })?;
    // 使用第三次磁盘读取检验最终状态，任一更新丢失都会缺少对应的键。
    let fields = fixture.0.load(Scope::Game("shared"))?;
    assert_eq!(fields["first"], "first");
    assert_eq!(fields["second"], "second");
    Ok(())
}
