//! 构造不同启动器和挂载盘的最小布局，验证真实助手在标准入口找到各自的版本。

use super::{fixture, helper, json, migrate_database};
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, PermissionsExt, symlink},
    path::Path,
};
use tempfile::tempdir;

pub(super) fn tool(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    let executable = path.join("proton");
    // 入口即使不能实际执行也应能被扫描，发现过程只检查普通文件的执行位。
    fixture(&executable, "#!/bin/false\n")?;
    fs::set_permissions(executable, fs::Permissions::from_mode(0o755))
}

#[test]
fn finds_packaged_launchers_and_secondary_steam_libraries() -> io::Result<()> {
    let user = tempdir()?;
    let home = user.path();
    migrate_database(home)?;
    // Flatpak 的配置和数据分别挂载，原生 Heroic 则必须服从另设的 XDG_CONFIG_HOME。
    let fixtures = [
        ("snap/steam/common/.local/share/Steam/steamapps/common/Official", "Steam"),
        (".var/app/com.valvesoftware.Steam/data/Steam/compatibilitytools.d/Flatpak", "Steam"),
        (".steam/debian-installation/compatibilitytools.d/Debian", "Steam"),
        ("External disk/steamapps/common/Classic", "Steam"),
        ("New/compatibilitytools.d/Modern", "Steam"),
        ("cfg/heroic/tools/proton/Hero", "Heroic"),
        (".var/app/net.lutris.Lutris/data/lutris/runners/wine/LutrisGE", "Lutris"),
        (".local/share/bottles/runners/Bottle", "Bottles"),
        ("custom/umu/compatibilitytools/UMU-Proton", "UMU"),
    ];
    for (suffix, _) in fixtures {
        tool(&home.join(suffix))?;
    }
    // Lutris 也可能安装普通 Wine。仅目录名称看起来像 Proton 不能授权或发现运行时。
    let wine = home.join(".local/share/lutris/runners/wine/NotProton");
    fs::create_dir_all(&wine)?;
    fixture(&wine.join("proton"), "not executable")?;
    let config = home.join(".steam/debian-installation/config");
    fs::create_dir_all(&config)?;
    // 同一份清单同时含旧版编号和新版 path，不能把注释或 apps 数值当作目录。
    let map = format!(
        r#""libraryfolders" {{ "1" "{}" "2" {{ "path" "{}" }} }}"#,
        home.join("External disk").display(),
        home.join("New").display()
    );
    fixture(&config.join("libraryfolders.vdf"), &map)?;
    // 在子进程设置覆盖目录，避免测试读取当前桌面正在使用的启动器数据。
    let output =
        helper(home, home).env("XDG_CONFIG_HOME", home.join("cfg")).env("UMU_FOLDERS_PATH", home.join("custom")).arg("local").output()?;
    let result = json(output)?;
    let versions = result["versions"].as_array().expect("本地版本列表");
    assert!(!versions.iter().any(|v| v["path"].as_str() == wine.to_str()));
    // 同一机器可能有系统级工具。按具体目录验证，避免依赖运行测试的发行版布局。
    for (suffix, source) in fixtures {
        let path = home.join(suffix);
        let row = versions.iter().find(|v| v["path"].as_str() == path.to_str()).expect(suffix);
        assert_eq!(row["source"], source);
        assert_eq!(row["managed"], false);
    }
    Ok(())
}

/// 遗留目录暂不可读时，不应连带隐藏仍可从大写发布根核实的版本。
#[test]
fn inaccessible_legacy_root_does_not_hide_the_committed_library() -> io::Result<()> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    let work = data.join("proton");
    let saved = "id='old.1.2'\nfamily='Retired'\nversion='v1'";
    let old = work.join("old.1.2");
    tool(&old)?;
    super::old_bundle(&old, "proton", saved)?;
    // 保留无收据的手动文件，确保后面的权限故障确实发生在旧根而不是新建空目录。
    fixture(&work.join("personal"), "保留")?;
    super::cli(home, "ui-proton", &["local"])?;
    let original = fs::metadata(&work)?.permissions();
    fs::set_permissions(&work, fs::Permissions::from_mode(0o0))?;
    // 特权 CI 可能绕过权限位，用普通文件暂时占住同名目录入口，确定走不可用分支。
    let offline = data.join("离线旧库");
    let privileged = fs::File::open(&work).is_ok();
    if privileged {
        super::relocate(&work, &offline)?;
        fixture(&work, "临时占用")?;
    }
    let answer = super::cli(home, "ui-proton", &["local"]);
    // 恢复权限后再断言，失败的用例也不能留下不可清理的临时目录。
    if privileged {
        assert_eq!(fs::read_to_string(&work)?, "临时占用");
        fs::remove_file(&work)?;
        super::relocate(&offline, &work)?;
    }
    fs::set_permissions(&work, original)?;
    let listing = answer?;
    let row = super::by_id(&listing, "old.1.2").expect("已提交安装");
    assert_eq!(row["missing"], false);
    assert_eq!(row["path"].as_str(), data.join("Proton/Retired/v1").to_str());
    assert_eq!(fs::read_to_string(work.join("personal"))?, "保留");
    Ok(())
}

/// 即使旧根为空也不能在别人的锁下删除，否则下一次打开同名路径会得到另一把锁。
#[test]
fn empty_legacy_root_survives_an_external_lock_until_the_next_local_scan() -> io::Result<()> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let old = home.join(".SSMT4-Linux/proton");
    fs::create_dir_all(&old)?;
    let held = fs::File::open(&old)?;
    held.lock()?;
    super::cli(home, "ui-proton", &["local"])?;
    assert_eq!(fs::metadata(&old)?.ino(), held.metadata()?.ino());
    drop(held);
    // 无需下一次安装或卸载；只读 local 一旦能取得同一个旧锁，就可以整理空根。
    super::cli(home, "ui-proton", &["local"])?;
    assert!(!old.try_exists()?);
    Ok(())
}

#[test]
fn linked_publication_root_refuses_import_but_a_disused_work_link_is_ignored() -> io::Result<()> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    let old = data.join("proton/owned");
    tool(&old)?;
    super::old_bundle(&old, "proton", "id='owned'\nfamily='Retired'\nversion='v1'")?;
    let outside = tempdir()?;
    let published = data.join("Proton");
    let unused = data.join("work");
    symlink(outside.path(), &published)?;
    symlink(outside.path(), &unused)?;
    // 发布根本身不可为链接，即使源的收据与运行时均有效也不能在外部写入。
    let import = || helper(home, home).arg("import").arg(&old).output();
    assert!(!import()?.status.success());
    assert!(fs::read_dir(outside.path())?.next().is_none());
    assert!(old.join("proton").is_file() && !data.join("Proton/Retired/v1").try_exists()?);
    // 只解除真正参与发布的那条链接；另一条必须保留到成功返回以后。
    fs::remove_file(&published)?;
    let accepted = json(import()?)?;
    assert_eq!(accepted["path"].as_str(), data.join("Proton/Retired/v1").to_str());
    assert_eq!(accepted["added"], false);
    assert_eq!(fs::read_link(unused)?, outside.path());
    assert!(fs::read_dir(outside.path())?.next().is_none());
    Ok(())
}

/// 每个反例只破坏一种归属证据，防止一个无效字段遮蔽另一条授权漏洞。
pub(super) fn unowned_copies(root: &Path, outside: &Path) -> io::Result<()> {
    // 文件齐全但版本名不符，以及完全正确但属于另一组件的标记，都不应被认领。
    for (id, leaf, version, kind) in
        [("marker", "empty", "empty", "proton"), ("moved", "elsewhere", "original", "proton"), ("wrong-kind", "dx", "dx", "dxvk")]
    {
        let tree = root.join(leaf);
        let receipt = format!("id='{id}'\nfamily='Retired'\nversion='{version}'\n");
        super::old_bundle(&tree, kind, &receipt)?;
        if id != "marker" {
            tool(&tree)?;
        }
    }
    // 外部正文和标记都与链接名匹配；真正缺少的是受管目录自身的所有权。
    tool(outside)?;
    super::old_bundle(outside, "proton", "id='alias'\nfamily='Retired'\nversion='linked'\n")?;
    symlink(outside, root.join("linked"))
}
