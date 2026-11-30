//! 从真实暂存和日志落盘处重开，覆盖跨进程恢复与链接拒绝。

use super::{disk, journal::Journal, model::Rules};
use crate::server::{
    game_install::{manifest::Choice, registry::Installed},
    task_cache,
};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::symlink,
};

fn record() -> Installed {
    Installed {
        game_id: "sample".into(),
        job_id: 7,
        folder: "Example".into(),
        channel: "cn".into(),
        quality: "HD".into(),
        version: "1".into(),
        plan_sha256: "a".repeat(64),
        entry: "Game.exe".into(),
    }
}

fn roots() -> io::Result<(tempfile::TempDir, File, File)> {
    let temp = tempfile::tempdir()?;
    let root = File::open(temp.path())?;
    let game = task_cache::child(&root, "game".as_ref())?;
    let store = task_cache::child(&root, "backup".as_ref())?;
    Ok((temp, game, store))
}

#[test]
fn scoped_rules_validate_paths_even_in_another_channel() {
    let choice = Choice { channel: "cn".into(), quality: "HD".into(), version: "1".into() };
    let parse = |rule: &str| toml::from_str::<Rules>(rule).unwrap().required_launcher(&choice);
    // 筛选条件不匹配不会掩盖绝对路径或父目录，
    // 也不会将另一渠道的启动器引入本次安装。
    assert!(parse("rules=[{action='launcher', path='../x', channels=['global']}]").is_err());
    assert!(parse("rules=[{action='launcher', path='/x'}]").is_err());
    assert_eq!(parse("rules=[{action='launcher', path='x', versions=['2']}]").unwrap(), None);
    assert_eq!(parse("rules=[{action='launcher', path='./tools/boot.exe', qualities=['HD']}]").unwrap().as_deref(), Some("tools/boot.exe"));
}

#[test]
fn interruption_recovers_only_original_or_target_content() -> io::Result<()> {
    let (temp, game, store) = roots()?;
    let row = record();
    // .disable 已落盘、后续目标尚未发布时宕机，
    // 磁盘回执仍有两份原件和全部目标。
    let mut pending = Journal::new(&row, "b".repeat(64));
    for name in ["first", "second"] {
        let staged = temp.path().join("game").join(name);
        let prepared = fs::write(&staged, name);
        prepared.map_err(|e| io::Error::new(e.kind(), format!("准备 {name}：{e}")))?;
        pending.disable((&game, &store), name)?;
    }
    pending.seal((&game, &store))?;
    // 在提交点直接执行第一项改名，后续步骤由全新载入的日志完成。
    disk::move_file(&game, "first", "first.disable")?;
    let mut reopened = Journal::load(&store, &row)?.unwrap();
    reopened.apply((&game, &store))?;
    assert!(temp.path().join("game/second.disable").is_file());
    // 重启后同样可完整还原，不依赖当前资源包或仍活跃的下载服务。
    reopened.restore((&game, &store))?;
    for name in ["first", "second"] {
        let restored = fs::read(temp.path().join("game").join(name))?;
        assert_eq!(restored, name.as_bytes());
    }
    Ok(())
}

#[test]
fn linked_parent_cannot_redirect_an_install_write() -> io::Result<()> {
    let (_temp, game, store) = roots()?;
    // 目标即使尚不存在也必须逐级验证父目录，
    // 不会在链接指向的目录创建文件。
    let outside = tempfile::tempdir()?;
    symlink(outside.path(), crate::server::filesystem::descriptor(&game).join("link"))?;
    let blob = disk::text_blob(&store, "test", 0o600)?;
    assert!(disk::publish((&game, &store), "link/Hello.exe", Some(&blob)).is_err());
    assert!(!outside.path().join("Hello.exe").exists());
    Ok(())
}
