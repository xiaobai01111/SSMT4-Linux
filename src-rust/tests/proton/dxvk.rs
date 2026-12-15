//! 用隔离 HOME 验证独立的来源缓存和本地卸载授权。
//! 不访问公网，避免影响用户的资源库，也不依赖上游发布是否可用。

use super::{database, fixture, json, migrate_database, seed_resource_index};
use std::{fs, io, path::Path, process::Command};
use tempfile::tempdir;

fn helper(home: &Path, kind: &str) -> Command {
    // 空路径下只能使用 Rust 后端，不能调用测试机的其他运行时。
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ssmt4-linux"));
    cmd.env("HOME", home).env("PATH", "").current_dir(home).env_remove("SSMT4_DOWNLOAD_SOCKET").arg(kind);
    cmd
}

#[test]
fn refreshing_one_kind_preserves_the_other_cache() -> Result<(), Box<dyn std::error::Error>> {
    let home = tempdir()?;
    migrate_database(home.path())?;
    seed_resource_index(home.path())?;
    let root = home.path().join(".SSMT4-Linux");
    for folder in ["Proton", "Dxvk", "Vkd3d"] {
        // 三份配置内容相同，区分缓存仅依赖资源类型。
        let directory = root.join("resource").join(folder);
        fs::create_dir_all(&directory)?;
        fixture(&directory.join("sources.toml"), "version=1\nsources=[]\n")?;
    }
    // 重刷相邻两个类别后才读取库，检测 DXVK 行在其他类别写入时是否被替换。
    for kind in ["ui-proton", "ui-dxvk", "ui-vkd3d", "ui-proton", "ui-vkd3d"] {
        let answer = helper(home.path(), kind).args(["remote", "--refresh"]).output()?;
        assert_eq!(json(answer)?, serde_json::json!([]));
    }
    // 同一份来源配置也必须按类别写入独立的缓存行，不能合并或落回任务缓存。
    let db = database(home.path())?;
    for kind in ["proton", "dxvk", "vkd3d"] {
        let (value, expires_at) =
            db.query_row("SELECT value, expires_at FROM cache WHERE key = ?1", [format!("catalog:{kind}")], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
            })?;
        let saved: serde_json::Value = serde_json::from_str(&value)?;
        assert_eq!(saved["catalog"]["payload"], serde_json::json!([]));
        assert_eq!(expires_at, saved["catalog"]["fetched_at"].as_i64().unwrap() + 86400);
    }
    assert!(!root.join("cache/catalog").try_exists()?);
    Ok(())
}

#[test]
fn only_dxvk_receipts_authorize_dxvk_removal() -> io::Result<()> {
    let home = tempdir()?;
    migrate_database(home.path())?;
    let directory = home.path().join(".SSMT4-Linux/dxvk/d7vk.1.2");
    fs::create_dir_all(&directory)?;
    let saved = "id='d7vk.1.2'\nversion='fixture'\nfamily='D7VK'\n";
    fixture(&directory.join(".ssmt4-proton.toml"), saved)?;
    let helper = || helper(home.path(), "ui-dxvk");
    // 即使版本标识一致，从 Proton 复制的收据也不能授权卸载。
    let refused = helper().args(["remove", "d7vk.1.2"]).output()?;
    assert!(!refused.status.success());
    fixture(&directory.join(".ssmt4-dxvk.toml"), saved)?;
    let listed = json(helper().arg("local").output()?)?;
    assert_eq!(listed["versions"][0]["family"], "D7VK");
    assert_eq!(listed["versions"][0]["canRemove"], true);
    assert_eq!(listed["releaseActions"]["d7vk.1.2"], "installed");
    // 小写旧目录消失仅代表迁移成功。验证大写目录的收据后，再对实际卸载目标断言。
    let installed = home.path().join(".SSMT4-Linux/DXVK/D7VK/fixture");
    assert_eq!(listed["versions"][0]["path"].as_str(), installed.to_str());
    assert_eq!(fs::read_to_string(installed.join(".ssmt4-dxvk.toml"))?, saved);
    assert!(!directory.exists());
    json(helper().args(["remove", "d7vk.1.2"]).output()?)?;
    assert!(!installed.exists());
    assert!(installed.parent().unwrap().is_dir());
    // 重扫本地库即可解除占用，不需要为了更新操作状态查询线上目录。
    let after = json(helper().arg("local").output()?)?;
    assert_eq!(after["releaseActions"], serde_json::json!({}));
    Ok(())
}

#[test]
fn inaccessible_family_preserves_registration_until_it_returns() -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let home = tempdir()?;
    migrate_database(home.path())?;
    let root = home.path().join(".SSMT4-Linux");
    let old = root.join("dxvk/tool.1.2");
    fs::create_dir_all(&old)?;
    fixture(&old.join(".ssmt4-dxvk.toml"), "id='tool.1.2'\nversion='v1'\nfamily='Tool'")?;
    let cmd = || helper(home.path(), "ui-dxvk");
    json(cmd().arg("local").output()?)?;
    let parent = root.join("DXVK/Tool");
    let actual = parent.join("v1");
    let saved = fs::metadata(&parent)?.permissions();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o0))?;
    // 普通用户真实经历 EACCES。特权测试环境仍用同一断言覆盖未挂载的情形。
    let bypasses_mode = fs::File::open(&parent).is_ok();
    let offline = root.join("offline");
    if bypasses_mode {
        let detach = fs::rename(&parent, &offline);
        detach?;
    }
    let listed = json(cmd().arg("local").output()?)?;
    // 离线登记仍显示原定路径，但既不是重新分配目标的依据，也不能授权移除登记。
    assert_eq!(listed["versions"][0]["path"].as_str(), actual.to_str());
    assert_eq!(listed["versions"][0]["missing"], true);
    assert_eq!(listed["versions"][0]["canRemove"], false);
    assert_eq!(listed["releaseActions"]["tool.1.2"], "installed");
    let refused = cmd().args(["remove", "tool.1.2"]).output()?;
    assert!(!refused.status.success());
    if bypasses_mode {
        let restore = fs::rename(offline, &parent);
        restore?;
    }
    fs::set_permissions(&parent, saved)?;
    // 此旧包没入口，但收据重新可核实，不应把受损版本遗留为不可卸载。
    assert_eq!(json(cmd().arg("local").output()?)?["versions"][0]["canRemove"], true);
    json(cmd().args(["remove", "tool.1.2"]).output()?)?;
    assert!(!actual.exists());
    Ok(())
}
