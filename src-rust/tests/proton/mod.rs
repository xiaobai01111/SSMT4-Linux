//! 用独立 HOME 验证来源初始化、离线扫描和安装目录的所有权。
//! 小写树迁入和业务库重建是两种不同操作：只有迁入能搬目录，两者都不得补造任务历史。

mod cache;
mod declarations;
mod discovery;
mod dxvk;
mod imports;
mod install_host;
mod recovery;
mod version_library;

use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs, io,
    os::unix::fs::{MetadataExt, symlink},
    path::Path,
    process::{Command, Output},
};
use tempfile::tempdir;

fn isolated(mut command: Command, home: &Path, cwd: &Path) -> Command {
    // 不从测试执行者的真实配置发现 Steam/UMU，也不连接到其桌面下载服务。
    command
        .env("HOME", home)
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_CACHE_HOME", home.join(".cache"))
        .env("XDG_DATA_DIRS", home.join("system-data"))
        .env_remove("STEAM_COMPAT_CLIENT_INSTALL_PATH")
        .env_remove("STEAM_COMPAT_LIBRARY_PATHS")
        .env_remove("UMU_FOLDERS_PATH")
        .env_remove("SSMT4_DOWNLOAD_SOCKET")
        .current_dir(cwd);
    command
}

fn app(home: &Path, cwd: &Path, kind: &str) -> Command {
    let mut command = isolated(Command::new(env!("CARGO_BIN_EXE_ssmt4-linux")), home, cwd);
    command.arg(kind);
    command
}

fn helper(home: &Path, cwd: &Path) -> Command {
    app(home, cwd, "ui-proton")
}

fn json(output: Output) -> io::Result<Value> {
    // CLI 的标准输出只含协议，失败时保留真正的来源诊断。
    if !output.status.success() {
        return Err(io::Error::other(String::from_utf8_lossy(&output.stderr).into_owned()));
    }
    serde_json::from_slice(&output.stdout).map_err(io::Error::other)
}

// 测试使用两个资源根，写入失败时需要知道是分发模板还是活动配置出了错。
fn fixture(path: &Path, contents: &str) -> io::Result<()> {
    let written = fs::write(path, contents);
    written.map_err(|e| io::Error::new(e.kind(), format!("写入测试文件 {}：{e}", path.display())))
}

fn seed_resource_index(cwd: &Path) -> io::Result<()> {
    // 使用正常的外部资源树触发首次引导；测试自行提供要登记的子清单。
    let parent = cwd.join("resource/resource");
    fs::create_dir_all(&parent)?;
    fixture(&parent.join("sources.toml"), "version = 1\nsources = []\n")
}

fn migrate_database(home: &Path) -> io::Result<()> {
    // 用显式维护命令登记空布局并建库；查询和安装助手不能补建丢失的数据库。
    let output = app(home, home, "db").arg("migrate").output()?;
    assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

#[test]
fn live_toml_survives_template_changes_and_an_offline_refresh() -> io::Result<()> {
    let home = tempdir()?;
    let app = tempdir()?;
    seed_resource_index(app.path())?;
    let templates = app.path().join("resource/Proton");
    fs::create_dir_all(&templates)?;
    let config = templates.join("sources.toml");
    // 空来源是合法的离线配置，可在没有 Python 的环境完成模板初始化。
    fixture(&config, "version = 1\nsources = []\n")?;
    let initial = helper(home.path(), app.path()).env("PATH", "").arg("remote").output()?;
    assert_eq!(json(initial)?, serde_json::json!([]));
    let active = home.path().join(".SSMT4-Linux/resource/Proton/sources.toml");
    let custom = "version=1\n[[sources]]\nid='custom'\nname='Custom Proton'\n[sources.assets]\n";
    // 刻意与旧版默认来源等长，验证是否升级取决于内容而非文件大小。
    let custom = format!("{custom:<404}");
    fixture(&active, &custom)?;
    // 旧版用户数据可以包含自定义脚本，Rust 只加载活动 TOML。
    fixture(&active.with_file_name("update.py"), "raise SystemExit(1)\n")?;
    fixture(&config, "invalid template")?;
    // 后续查询从不含分发资源的任意目录启动，必须仍读到用户的修改。
    let updated = helper(home.path(), home.path()).arg("remote").output()?;
    assert_eq!(json(updated)?[0]["name"], "Custom Proton");
    assert_eq!(fs::read_to_string(&active)?, custom);
    // 活动来源出现语法错误要报告给用户，不能偷偷以分发模板替代。
    fixture(&active, "broken [")?;
    let failed = helper(home.path(), app.path()).arg("remote").output()?;
    assert!(!failed.status.success());
    assert_eq!(fs::read_to_string(&active)?, "broken [");
    // 本地目录扫描可独立运行，即使此时没有任何可用的远程来源。
    let local = helper(home.path(), home.path()).arg("local").output()?;
    assert!(json(local)?["versions"].is_array());
    Ok(())
}

/// 备份和交换均须同卷改名；两个路径同时入诊断，区分备份失败与归还原树失败。
fn relocate(from: &Path, to: &Path) -> io::Result<()> {
    let result = fs::rename(from, to);
    result.map_err(|e| io::Error::new(e.kind(), format!("{} → {}：{e}", from.display(), to.display())))
}

#[test]
fn external_versions_and_directory_aliases_cannot_be_uninstalled() -> io::Result<()> {
    let home = tempdir()?;
    migrate_database(home.path())?;
    let library = home.path().join(".SSMT4-Linux/proton");
    let external = home.path().join(".local/share/Steam/compatibilitytools.d/Other");
    discovery::tool(&external)?;
    fs::create_dir_all(&library)?;
    // 链接外的安装即使含有同名收据，也不能授予应用删除所指目录的权限。
    fixture(&external.join(".ssmt4-proton.toml"), "id='alias'\nversion='other'\n")?;
    symlink(&external, library.join("alias"))?;
    // 两个扫描入口应合并为真实路径，且卸载权限不能通过别名传递。
    let local = json(helper(home.path(), home.path()).arg("local").output()?)?;
    let versions = local["versions"].as_array().expect("本地列表");
    let matches: Vec<_> = versions.iter().filter(|v| v["path"].as_str() == external.to_str()).collect();
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["managed"], false);
    assert_eq!(matches[0]["source"], "Steam");
    assert_eq!(matches[0]["version"], "Other");
    // 同时覆盖通过受管库别名和显式上级路径发起的卸载。
    for id in ["alias", "../Other"] {
        let result = helper(home.path(), home.path()).args(["remove", id]).output()?;
        assert!(!result.status.success());
    }
    assert_eq!(fs::read_to_string(external.join("proton"))?, "#!/bin/false\n");
    Ok(())
}

fn cli(home: &Path, kind: &str, args: &[&str]) -> io::Result<Value> {
    // 绕过桌面宿主，重启也要从同一个隔离 HOME 重新发现登记。
    json(app(home, home, kind).args(args).output()?)
}

fn database(home: &Path) -> rusqlite::Result<Connection> {
    // 写入故障注入只能针对已由生产助手创建的库；禁止默默新建空数据库。
    Connection::open_with_flags(home.join(".SSMT4-Linux/config/ssmt4.sqlite3"), rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
}

fn old_bundle(path: &Path, kind: &str, receipt: &str) -> io::Result<()> {
    // 仅写磁盘收据，不提前替首次扫描决定版本归属。
    fs::create_dir_all(path)?;
    fixture(&path.join(format!(".ssmt4-{kind}.toml")), receipt)
}

fn by_id<'a>(listing: &'a Value, id: &str) -> Option<&'a Value> {
    listing["versions"].as_array()?.iter().find(|row| row["id"] == id)
}

// 来源名含路径分隔符，归属检查应使用转义后的发布名，不能把收据拆成多级目录。
const OLD_RECEIPT: &str = "id='retired.5.42'\nfamily='已下架 / GE'\nversion='v 1'\ninstall_job=71\n";

// 任务号与旧收据故意重合，且暂停任务尚无冻结的发布计划。
const PAUSED_JOB: &str = r#"{"id":71,"kind":"proton","release_id":"retired.5.42","phase":"paused","release":null,"work_name":null}"#;

fn legacy_trees(data: &Path) -> io::Result<()> {
    let old = data.join("proton/retired.5.42");
    discovery::tool(&old)?;
    old_bundle(&old, "proton", OLD_RECEIPT)?;
    // 重建前后的任务编号可能重合；老收据的 install_job 不是完成这项活动任务的凭证。
    let task = data.join("cache/71");
    fs::create_dir_all(&task)?;
    fixture(&task.join("job.json"), PAUSED_JOB)?;
    // 旧图形包仅能证明归属，不能因为有许可证就升级为已验证二进制。
    let dxvk = data.join("dxvk/orphan");
    old_bundle(&dxvk, "dxvk", "id='orphan'\nversion=''\n")?;
    fixture(&dxvk.join("license"), "only ownership survives")?;
    let source = data.join("vkd3d/old-wine");
    old_bundle(&source, "vkd3d", "id='old-wine'\nfamily='WineHQ'\nversion='1.0'\n")?;
    fs::create_dir_all(source.join("wine-vkd3d/include"))?;
    fixture(&source.join("wine-vkd3d/include/vkd3d.h"), "/* API */")?;
    // 源配置损坏不应影响本地归属；隐藏缓存及错类目录不进入迁移。
    // 特意不给这些样本准备任何有效的上游缓存或 HTTP 服务。
    fs::create_dir_all(data.join("resource/Proton"))?;
    fixture(&data.join("resource/Proton/sources.toml"), "invalid [")?;
    old_bundle(&data.join("proton/.cache"), "proton", OLD_RECEIPT)?;
    old_bundle(&data.join("proton/wrong"), "dxvk", "id='wrong'\nversion='ok'\n")?;
    Ok(())
}

fn verify_legacy_proton(home: &Path, data: &Path) -> io::Result<()> {
    let old = data.join("proton/retired.5.42");
    let inode = fs::metadata(&old)?.ino();
    let target = data.join("Proton/已下架 %2F GE/v 1");
    // 首个独立命令为 import 时，返回已搬走的新路径，但不能新增外部导入登记。
    let imported = json(helper(home, home).arg("import").arg(&old).output()?)?;
    assert_eq!(imported["added"], false);
    assert_eq!(imported["path"].as_str(), target.to_str());
    assert_eq!(fs::metadata(&target)?.ino(), inode);
    assert_eq!(fs::read_to_string(target.join(".ssmt4-proton.toml"))?, OLD_RECEIPT);
    let list = cli(home, "ui-proton", &["local"])?;
    let row = by_id(&list, "retired.5.42").expect("旧 Proton 安装");
    assert_eq!(row["familyId"], "retired");
    assert_eq!(row["packageType"], "binary");
    assert_eq!(row["missing"], false);
    // 老收据没有架构字段；当前机器的架构不能补作历史安装证据。
    assert!(row["arch"].is_null());
    for excluded in ["proton/.cache", "proton/wrong"] {
        assert!(data.join(excluded).is_dir());
    }
    assert_eq!(list["directory"].as_str(), data.join("Proton").to_str());
    Ok(())
}

#[test]
fn legacy_installations_migrate_offline_without_rewriting_receipts_or_finishing_jobs() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    legacy_trees(&data)?;
    verify_legacy_proton(home, &data)?;
    let list = cli(home, "ui-dxvk", &["local"])?;
    let row = by_id(&list, "orphan").expect("历史无家族版本");
    // 空标签保留 ID 作本地展示，而不是在源文件中补写字段。
    assert_eq!(row["version"], "orphan");
    assert_eq!(row["family"], "其他本地版本");
    assert!(row["familyId"].is_null());
    assert_eq!(row["packageType"], "unknown");
    // 头文件证明 VKD3D 是源码布局，验证成功的 Proton 不能替它充当二进制证据。
    let list = cli(home, "ui-vkd3d", &["local"])?;
    assert_eq!(by_id(&list, "old-wine").unwrap()["packageType"], "source");
    assert!(data.join("VKD3D/WineHQ/1.0/wine-vkd3d/include/vkd3d.h").is_file());
    assert_eq!(fs::read_to_string(data.join("cache/71/job.json"))?, PAUSED_JOB);
    // 重放老收据只更新安装登记，下载中心仍应保留既有待办及其阶段。
    let db = database(home)?;
    assert_eq!(db.query_row("SELECT count(*) FROM install_history", [], |r| r.get::<_, i64>(0))?, 0);
    // 有确定旧叶名和收据的历史无家族包可以卸载，但不能误删仍在使用的任务缓存。
    cli(home, "ui-vkd3d", &["remove", "old-wine"])?;
    cli(home, "ui-dxvk", &["remove", "orphan"])?;
    assert!(!data.join("DXVK/其他本地版本/orphan").exists());
    assert!(data.join("VKD3D/WineHQ").is_dir());
    assert!(!data.join("VKD3D/WineHQ/1.0").exists());
    assert_eq!(fs::read_to_string(data.join("cache/71/job.json"))?, PAUSED_JOB);
    Ok(())
}

/// 用户自行移开业务库后，无路径签名的旧收据须由组件、冻结路径与实际负载共同佐证。
#[test]
fn rebuilt_registry_rediscovers_published_trees_in_place_and_refuses_unproven_copies() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    let proton = data.join("Proton/已下架 %2F GE/v 1");
    discovery::tool(&proton)?;
    old_bundle(&proton, "proton", OLD_RECEIPT)?;
    // 同时固定版本目录和启动器的 inode，可区分就地登记与复制再删除。
    let launcher = proton.join("proton");
    let original = (fs::metadata(&proton)?.ino(), fs::metadata(&launcher)?.ino());
    let scan = || cli(home, "ui-proton", &["local"]);
    // 先确认正常库能登记发布树；后面移开的是已有登记的数据库。
    assert!(by_id(&scan()?, "retired.5.42").is_some());
    let database_file = data.join("config/ssmt4.sqlite3");
    let backup = home.join("用户保留的数据库");
    relocate(&database_file, &backup)?;
    let prior = fs::read(&backup)?;
    let root = data.join("Proton/Retired");
    let outside = home.join("外部安装");
    discovery::unowned_copies(&root, &outside)?;
    migrate_database(home)?;
    // 两次独立扫描要么都采用同一发布物，要么就暴露登记时复制或重复插入的问题。
    for _ in 0..2 {
        let list = scan()?;
        let row = by_id(&list, "retired.5.42").expect("找回已发布的 Proton");
        assert_eq!(row["path"].as_str(), proton.to_str());
        assert_eq!(row["managed"], true);
        assert_eq!(row["missing"], false);
        assert_eq!(row["packageType"], "binary");
        assert_eq!((fs::metadata(&proton)?.ino(), fs::metadata(&launcher)?.ino()), original);
        assert_eq!(fs::read_to_string(proton.join(".ssmt4-proton.toml"))?, OLD_RECEIPT);
        for id in ["marker", "moved", "wrong-kind", "alias"] {
            assert!(by_id(&list, id).is_none());
            assert!(cli(home, "ui-proton", &["remove", id]).is_err());
        }
        // 可还原收据中的任务号，但不能据此生成一条成功的安装历史。
        let db = database(home)?;
        let found = db.query_row("SELECT release_id, install_job FROM managed_installations", [], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))
        })?;
        assert_eq!(found, ("retired.5.42".into(), 71));
        assert_eq!(db.query_row("SELECT count(*) FROM managed_installations", [], |r| r.get::<_, i64>(0))?, 1);
        assert_eq!(db.query_row("SELECT count(*) FROM install_history", [], |r| r.get::<_, i64>(0))?, 0);
    }
    cli(home, "ui-proton", &["remove", "retired.5.42"])?;
    assert!(!proton.try_exists()?);
    // 删除已重新登记的版本不取得那些未能证明归属的候选目录。
    for leaf in ["empty", "elsewhere", "dx", "linked"] {
        assert!(root.join(leaf).is_dir());
    }
    assert_eq!(fs::read_to_string(outside.join("proton"))?, "#!/bin/false\n");
    let preserved = fs::read(backup)?;
    assert_eq!(preserved, prior);
    Ok(())
}

#[test]
fn conflicting_target_preserves_old_tree_and_allows_other_versions() -> io::Result<()> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    let occupied = data.join("Proton/Family/v1");
    // 目标由家族与版本共同冻结，碰到手动安装也不能只按发行版 ID 改写目标。
    fs::create_dir_all(&occupied)?;
    fixture(&occupied.join("unrelated"), "手动安装")?;
    let old = data.join("proton/busy");
    discovery::tool(&old)?;
    old_bundle(&old, "proton", "id='busy'\nfamily='Family'\nversion='v1'\n")?;
    // 同家族的第二个版本使用不同目标，用来验证冲突不会阻塞整类登记。
    old_bundle(&data.join("proton/ok"), "proton", "id='ok'\nfamily='Family'\nversion='v2'\n")?;
    let listing = cli(home, "ui-proton", &["local"])?;
    assert!(listing["warnings"].as_array().unwrap().iter().any(|w| w.as_str().unwrap().contains("busy")));
    assert!(old.join("proton").is_file() && occupied.join("unrelated").is_file());
    assert!(by_id(&listing, "busy").is_none());
    assert_eq!(by_id(&listing, "ok").unwrap()["missing"], false);
    // 入口损坏但原收据完整仍能卸载；另一个目录绝不能因为没有收据而被覆盖。
    cli(home, "ui-proton", &["remove", "ok"])?;
    assert!(!data.join("Proton/Family/v2").exists());
    assert!(old.is_dir() && occupied.is_dir());
    Ok(())
}
