//! 用真实索引和共享租约复现从旧控制目录离线升级。
use super::{CONTROL, identity, plan, reply, run, sample, seed};
use serde_json::Value;
use std::{fs, io, os::unix::fs::PermissionsExt, path::Path};

const LEGACY_CONTROL: &str = ".ssmt4-linux-locations";

#[test]
fn fresh_install_keeps_storage_control_in_the_default_data_root() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    // 不预建默认根；新装必须由实际启动流程创建租约和恢复标记。
    let result = run(home.path(), &[])?;
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let root = home.path().join(".SSMT4-Linux");
    // 显式选择当前目录要写索引，但不应形成迁移待办。
    let saved = plan(home.path(), "data", &root)?;
    assert_eq!(saved["pending"], false);
    assert_eq!(saved["active"]["data"].as_str(), root.to_str());

    // 不跟随链接，否则指向别处的私有目录也会通过权限断言。
    let control = home.path().join(CONTROL);
    for path in [&control, &control.join("sessions")] {
        let info = fs::symlink_metadata(path)?;
        assert!(info.is_dir(), "{}", path.display());
        assert_eq!(info.permissions().mode() & 0o777, 0o700, "{}", path.display());
    }
    for file in ["locations.json", "metadata-v1"] {
        let info = fs::symlink_metadata(control.join(file))?;
        assert!(info.is_file(), "{file}");
        assert_eq!(info.permissions().mode() & 0o777, 0o600, "{file}");
    }
    assert!(!home.path().join(LEGACY_CONTROL).try_exists()?);
    Ok(())
}

// 字节相同还不够，调用方会另查 inode，以区分换名与复制或重建。
fn assert_payload(control: &Path, index: &[u8], marker: &[u8]) -> io::Result<()> {
    let current_index = fs::read(control.join("locations.json"))?;
    let current_marker = fs::read(control.join("metadata-v1"))?;
    assert_eq!(current_index, index, "{}", control.display());
    assert_eq!(current_marker, marker, "{}", control.display());
    Ok(())
}

#[test]
fn upgrades_the_offline_legacy_control_without_replacing_its_entries() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let root = seed(home.path())?;
    let config = home.path().join("custom-config");
    let destination = home.path().join("next-data");
    fs::create_dir(&config)?;
    fs::create_dir(&destination)?;
    // 已生效的独立配置和待生效的数据根必须分别保留。
    plan(home.path(), "config", &config)?;
    assert_eq!(reply(home.path(), &["storage-bootstrap"])?["error"], Value::Null);
    let scheduled = plan(home.path(), "data", &destination)?;
    assert_eq!(scheduled["active"]["data"].as_str(), root.to_str());
    assert_eq!(scheduled["active"]["config"].as_str(), config.to_str());
    assert_eq!(scheduled["pending"], true);

    // 模拟上一版本的发布布局，保留真实待办中的路径和父目录身份。
    let control = home.path().join(CONTROL);
    let old = home.path().join(LEGACY_CONTROL);
    let names = [".", "sessions", "locations.json", "metadata-v1"];
    let identities = names.iter().map(|name| identity(&control.join(name))).collect::<io::Result<Vec<_>>>()?;
    let index = fs::read(control.join("locations.json"))?;
    let marker = fs::read(control.join("metadata-v1"))?;
    let parked = fs::rename(&control, &old);
    parked?;

    // 只持业务会话锁，不占索引锁；否则进程可能只是在等正常的索引串行化。
    let lease = fs::File::open(old.join("sessions"))?;
    lease.lock_shared()?;
    let blocked = run(home.path(), &["ui-storage"])?;
    assert!(!blocked.status.success(), "{blocked:?}");
    assert!(!control.try_exists()?);
    assert_eq!(identity(&old)?, identities[0]);
    assert_payload(&old, &index, &marker)?;
    drop(lease);

    // 先只读布局，避免执行待办而提前改写原始索引。
    assert_eq!(reply(home.path(), &["ui-storage"])?, scheduled);
    assert!(!old.try_exists()?);
    for (name, original) in names.into_iter().zip(identities) {
        assert_eq!(identity(&control.join(name))?, original, "{name}");
    }
    assert_payload(&control, &index, &marker)?;

    // 下一次引导正常提交旧待办，并继续使用同一份恢复标记。
    let activated = reply(home.path(), &["storage-bootstrap"])?;
    assert_eq!(activated["error"], Value::Null);
    assert_eq!(activated["pending"], false);
    assert_eq!(activated["active"]["data"].as_str(), destination.to_str());
    assert_eq!(activated["active"]["config"].as_str(), config.to_str());
    assert_eq!(fs::read_to_string(destination.join("electron/profile"))?, "会话数据");
    let current_marker = fs::read(control.join("metadata-v1"))?;
    assert_eq!(current_marker, marker);
    Ok(())
}

#[test]
fn refuses_to_overwrite_either_control_directory_when_both_exist() -> io::Result<()> {
    let home = tempfile::tempdir()?;
    let control = home.path().join(CONTROL);
    let old = home.path().join(LEGACY_CONTROL);
    fs::create_dir_all(&control)?;
    fs::create_dir(&old)?;
    let index = |path: &Path| path.join("locations.json");
    // 两份都是可读索引；忽略其中一份不能靠解析失败来通过测试。
    let old_index = r#"{"active":{},"pending":null,"error":"legacy"}"#;
    let fixed_index = r#"{"active":{},"pending":null,"error":"fixed"}"#;
    sample(index(&old), old_index)?;
    let old_id = identity(&old)?;
    let control_id = identity(&control)?;
    // 空目录也是冲突，不能只在目录已写入数据时才拒绝替换。
    let blocked = run(home.path(), &["ui-storage"])?;
    assert!(!blocked.status.success(), "{blocked:?}");
    assert!(fs::read_dir(&control)?.next().is_none());
    sample(index(&control), fixed_index)?;
    let blocked = run(home.path(), &["ui-storage"])?;
    assert!(!blocked.status.success(), "{blocked:?}");
    assert_eq!(identity(&old)?, old_id);
    assert_eq!(identity(&control)?, control_id);
    assert_eq!(fs::read_to_string(index(&old))?, old_index);
    assert_eq!(fs::read_to_string(index(&control))?, fixed_index);
    Ok(())
}
