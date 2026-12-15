//! 通过真实助手验证外部 Proton 的登记、离线恢复和卸载权限。

use super::{discovery::tool, fixture, helper, json, migrate_database};
use serde_json::Value;
use std::{fs, io, os::unix::fs::symlink, path::Path};
use tempfile::tempdir;

fn action(home: &Path, verb: &str, path: &Path) -> io::Result<Value> {
    json(helper(home, home).arg(verb).arg(path).output()?)
}

fn local(home: &Path, path: &Path) -> io::Result<Vec<Value>> {
    let listing = json(helper(home, home).arg("local").output()?)?;
    // 可以同时存在系统级安装。只对当前临时目录对应的条目做断言。
    let versions = listing["versions"].as_array().expect("本地版本");
    Ok(versions.iter().filter(|v| v["path"].as_str() == path.to_str()).cloned().collect())
}

#[test]
fn register_and_forget_preserve_an_external_installation() -> io::Result<()> {
    let user = tempdir()?;
    let home = user.path();
    migrate_database(home)?;
    let original = home.join("外接盘/GE-Proton");
    let alias = home.join("快捷方式");
    tool(&original)?;
    symlink(&original, &alias)?;
    // 两次导入来自独立进程；目录别名只应定位到已登记的真实路径。
    let initial = action(home, "import", &alias)?;
    assert_eq!(initial["path"].as_str(), original.to_str());
    assert_eq!(initial["added"], true);
    assert_eq!(action(home, "import", &original)?["added"], false);
    let rows = local(home, &original)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["source"], "手动导入");
    assert_eq!(rows[0]["imported"], true);
    assert_eq!(rows[0]["managed"], false);
    assert_eq!(rows[0]["canRemove"], false);
    let listing = json(helper(home, home).arg("local").output()?)?;
    assert_eq!(listing["releaseActions"], serde_json::json!({}));
    // 手动导入没有安装收据，即使向助手显式发送卸载标识也不能删除工具。
    assert!(action(home, "remove", Path::new("GE-Proton")).is_err());
    let detached = home.join("断开的盘");
    let detach = fs::rename(&original, &detached);
    detach?;
    assert_eq!(local(home, &original)?[0]["missing"], true);
    let mount = fs::rename(&detached, &original);
    mount?;
    assert_eq!(local(home, &original)?[0]["missing"], false);
    // 连续移除两次都能成功；原安装可直接再次用于导入。
    action(home, "forget", &original)?;
    action(home, "forget", &original)?;
    assert!(local(home, &original)?.is_empty());
    assert!(original.join("proton").is_file());
    Ok(())
}

#[test]
fn rejects_invalid_roots_and_locates_existing_steam_tools() -> io::Result<()> {
    let user = tempdir()?;
    let home = user.path();
    migrate_database(home)?;
    let steam = home.join(".steam/root/steamapps/common/Proton Experimental");
    tool(&steam)?;
    // Steam 已发现的目录保持其来源，不增加一份手动登记。
    assert_eq!(action(home, "import", &steam)?["added"], false);
    let rows = local(home, &steam)?;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["source"], "Steam");
    assert_eq!(rows[0]["imported"], false);
    let invalid = home.join("empty");
    fs::create_dir(&invalid)?;
    assert!(action(home, "import", &invalid).is_err());
    // 入口必须是普通可执行文件，只取名为 proton 的文档不能导入。
    fixture(&invalid.join("proton"), "无执行位")?;
    assert!(action(home, "import", &invalid).is_err());
    assert!(action(home, "import", &steam.join("proton")).is_err());
    assert!(local(home, &invalid)?.is_empty());
    Ok(())
}
