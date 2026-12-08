//! 用临时目录核验活动档案和工作副本的交接身份，不启动 Chromium。
use super::*;
use std::fs;

// 重命名保留 inode，才能独立构造「同档案、不同活动根」的现场。
fn move_fixture(from: &Path, to: &Path) -> io::Result<()> {
    let moved = fs::rename(from, to);
    moved.map_err(|error| io::Error::new(error.kind(), format!("无法移动 Chromium 测试目录 {}：{error}", from.display())))
}

#[test]
fn active_handoff_rejects_profile_and_data_root_substitutions() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let data = temp.path().join("data");
    let path = data.join(PROFILE_DIR);
    fs::create_dir_all(&path)?;
    let profile = Profile::locate(&data)?;
    profile.verify_active(&data, &open_existing(&data)?)?;

    let held = temp.path().join("held");
    move_fixture(&path, &held)?;
    fs::create_dir(&path)?;
    // 保留原档案、只换同名入口，避免把「文件丢失」误当成身份变更。
    assert!(profile.verify_active(&data, &open_existing(&data)?).is_err());

    // 同一个档案移到取代活动根的目录中，也不继承本轮根授权。
    move_fixture(&data, &temp.path().join("old-data"))?;
    fs::create_dir(&data)?;
    move_fixture(&held, &path)?;
    let named = open_existing(&path)?;
    assert!(profile.matches_directory(&named)?);
    assert!(profile.verify_active(&data, &open_existing(&data)?).is_err());
    Ok(())
}

#[test]
fn staged_handoff_uses_its_own_directory_and_rejects_a_late_replacement() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("copy");
    fs::create_dir(&path)?;
    // 给旧句柄与同名新目录写入不同值，才能核对交接读数来自哪一侧。
    let write_value = |bytes: &[u8]| fs::write(path.join("value"), bytes);
    write_value(b"authorized copy")?;
    let profile = Profile::staged(path.clone(), "original-volume:7".into(), open_existing(&path)?);
    let handed_off = profile.open_handoff()?;

    move_fixture(&path, &temp.path().join("held"))?;
    fs::create_dir(&path)?;
    write_value(b"replacement")?;

    // 拒绝新交接后，已交给浏览器的句柄仍须指向原工作副本。
    assert!(profile.verify_handoff().is_err());
    assert!(profile.open_handoff().is_err());
    let held = fs::read(descriptor(&handed_off).join("value"))?;
    let replacement = fs::read(path.join("value"))?;
    assert_eq!(held, b"authorized copy");
    assert_eq!(replacement, b"replacement");
    Ok(())
}
