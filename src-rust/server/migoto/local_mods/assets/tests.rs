//! 使用临时 HOME 和真实任务收据验证 CLI；不读工作树资源或玩家的游戏目录。

use super::super::super::ui_migoto;
use super::super::{
    ArchivePackage, MigotoMode, archive_published, install_archive, mode_workspace, prepare_workspace,
    tests::{MOD_INI, assert_body_conflict, fixture, mod_zip},
};
use super::*;
use crate::server::{
    config::DATABASE_FILE,
    database::Database,
    game_install::{layout, manifest::ArchiveFormat, registry},
};
use anyhow::Context;
use serde_json::{Value, json};
use std::{
    env,
    ffi::OsString,
    os::unix::{ffi::OsStringExt, fs::symlink, net::UnixListener},
    path::PathBuf,
    process::Command,
};

const INSPECT: &str = "inspect-mod-assets";
const OPEN: &str = "open-mod-assets";
const TOKEN: &str = "ab0123456789abcdab0123456789abcd";

// 同一份来源同时覆盖专用存储、共享存储和不受支持的普通导入器。
const SOURCES: &str = r#"
[[sources]]
id = "zzmi"
name = "ZZMI"
repo = "example/zzmi"
game_id = "zenless"
[sources.dx12]
version = "v1.3.28"
argument = "-use-d3d12"
sha256 = "9f76b68a869246cd40b506d91acfc8ca7ead2dbce10239e3406f9eb5da94c9ad"
[[sources]]
id = "wwmi"
name = "WWMI"
repo = "example/wwmi"
game_id = "wuthering-waves"
[sources.wwmi_dx12]
package = "wwmi-dx12"
runtime_sha256 = "0303030303030303030303030303030303030303030303030303030303030303"
[[sources]]
id = "wwmi-dx12"
name = "WWMI-DX12"
repo = "lekarsenten/wwmi-dx12"
provider = "github_releases"
[sources.assets]
x86_64 = ["wwmi-dx12-{version}.zip"]
[sources.pinned]
version = "v7.4.2"
size = 42
sha256 = "0101010101010101010101010101010101010101010101010101010101010101"
published_at = "2026-01-01T00:00:00Z"
[[sources]]
id = "ordinary"
name = "Ordinary"
repo = "example/ordinary"
game_id = "other"
"#;

fn isolated(name: &str, scenario: impl FnOnce() -> anyhow::Result<()>) -> anyhow::Result<()> {
    const MARKER: &str = "SSMT4_TEST_MOD_ASSETS";
    if let Some(home) = env::var_os(MARKER) {
        assert_eq!(env::var_os("HOME"), Some(home));
        return scenario();
    }
    // 只给精确匹配的测试子进程设置环境，避免并行单测误用开发或生产存储。
    let home = tempfile::tempdir().context("创建资源检查命令的临时 HOME")?;
    let output = Command::new(env::current_exe().context("定位当前测试程序")?)
        .args(["--exact", &format!("server::migoto::local_mods::assets::tests::{name}")])
        .env("HOME", home.path())
        .env_remove("SSMT4_DESKTOP_PORT")
        .env_remove("SSMT4_WORKTREE_RESOURCES")
        .env(MARKER, home.path())
        .output()
        .with_context(|| format!("在临时 HOME 内执行资源目录用例 {name}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    // 精确筛选不到用例也会退出成功，不把这种情况当成验证通过。
    assert!(output.status.success() && stdout.contains("running 1 test\n"), "{stdout}{}", String::from_utf8_lossy(&output.stderr));
    Ok(())
}

fn database_path(data: &Path) -> anyhow::Result<PathBuf> {
    let _layout = locations::writer_session()?;
    fixture(data, "resource/3DMigoto/sources.toml", SOURCES)?;
    let config = data.join("config");
    fs::create_dir_all(&config).with_context(|| format!("创建测试配置目录 {}", config.display()))?;
    Ok(config.join(DATABASE_FILE))
}

fn database(data: &Path) -> anyhow::Result<Connection> {
    let path = database_path(data)?;
    let db = Connection::open(&path).with_context(|| format!("打开旧版夹具库 {}", path.display()))?;
    // 直接使用旧版的真实结构；若命令误入初始化入口，读取会失败或写入新版对象。
    db.execute_batch(include_str!("../../../../databases/baselines/V1__launcher.sql")).context("载入首发业务库结构")?;
    db.execute_batch(include_str!("../../../../databases/migrations/V2__game_directory_imports.sql")).context("增加旧版外部导入表")?;
    Ok(db)
}

fn schema_version(db: &Connection) -> anyhow::Result<i64> {
    let version = db.pragma_query_value(None, "schema_version", |row| row.get(0));
    version.context("读取旧库结构版本")
}

fn managed(db: &Connection, task: &Path, folder: &str) -> anyhow::Result<()> {
    // 正式收据随后从同一行读回，避免夹具先天地同时命中多个错误。
    // 超过 JavaScript 安全整数的任务号仍应按登记的十进制原文匹配。
    let sql = "INSERT INTO game_installations (game_id,job_id,folder,channel,quality,version,entry,plan_sha256)
        VALUES ('zenless',9007199254740993,?1,'test','test','1','Game.exe',printf('%064d',0))";
    let inserted = db.execute(sql, [folder]);
    inserted.context("登记绝区零受管安装夹具")?;
    fs::create_dir_all(task).with_context(|| format!("创建受管任务夹具 {}", task.display()))?;
    save_managed_receipt(db, task)
}

fn save_managed_receipt(db: &Connection, task: &Path) -> anyhow::Result<()> {
    let receipt = registry::lookup(db, "zenless").context("读取待写回的受管登记")?.expect("fixture has managed task");
    let dir = File::open(task).with_context(|| format!("固定受管任务夹具 {}", task.display()))?;
    task_cache::save(&dir, layout::RECEIPT.as_ref(), &receipt).context("写入与登记匹配的安装收据")?;
    Ok(())
}

// 返回 io::Error 原件，便于断言结构化业务错误而不是翻译后的诊断字符串。
fn call_assets(action: &str, body: Value) -> io::Result<Value> {
    let mut out = Vec::new();
    ui_migoto(&[action.into()], serde_json::to_vec(&body)?.as_slice(), &mut out)?;
    Ok(serde_json::from_slice(&out)?)
}

fn reply(action: &str, body: Value) -> anyhow::Result<Value> {
    call_assets(action, body).with_context(|| format!("读取资源目录动作 {action} 的回执"))
}

fn link(from: impl AsRef<Path>, to: &Path) -> anyhow::Result<()> {
    symlink(from, to).with_context(|| format!("创建测试链接 {}", to.display()))
}

fn remove_fixture(path: &Path) -> anyhow::Result<()> {
    fs::remove_file(path).with_context(|| format!("移除夹具条目 {}", path.display()))
}

fn move_fixture(from: &Path, to: &Path) -> anyhow::Result<()> {
    let moved = fs::rename(from, to);
    moved.with_context(|| format!("将夹具 {} 移到 {}", from.display(), to.display()))
}

#[test]
fn mod_assets_resolves_managed_dx12_and_only_opens_the_selected_child() -> anyhow::Result<()> {
    isolated("mod_assets_resolves_managed_dx12_and_only_opens_the_selected_child", || {
        let data = UserDirs::current().context("定位绝区零用例的临时数据根")?.data_dir();
        let db = database(&data)?;
        let id = "9007199254740993";
        let task = data.join("Game").join(id);
        managed(&db, &task, "Mod")?;
        // Mod 是离线正文，专用资源页不能用无关的双根扫描拦截它。
        // 无关目录即使是损坏链接，也不放宽专用目录本身的安全检查。
        for dir in ["Mod", ".Mod", "ShaderFixes"] {
            link("missing", &task.join(dir))?;
        }
        let target = || json!({"game":"zenless","task":id});
        let root = task.join(DX12);
        // 检查缺失目录也必须保留旧库的表结构，不触发桌面初始化。
        let schema = schema_version(&db)?;
        assert_eq!(reply(INSPECT, target())?, json!({"path":root,"exists":false,"entries":[]}));
        assert!(!root.exists());
        assert!(!data.join("Game/.use-zenless").exists());
        assert_eq!(schema_version(&db)?, schema);
        // 读不争游戏锁，显式创建则应被已有游戏租约挡住。
        let lease = guard::game("zenless").context("占用绝区零测试任务的游戏租约")?;
        assert_eq!(reply(INSPECT, target())?["exists"], false);
        assert_eq!(call_assets(OPEN, target()).unwrap_err().kind(), io::ErrorKind::WouldBlock);
        drop(lease);
        assert_eq!(reply(OPEN, target())?, json!({"path":root}));
        assert!(root.is_dir());
        assert!(!task.join(".ModDX12").exists());
        assert_dx12_listing_and_open(&root, target())?;
        // 不受支持的导入器、非规范任务号和渲染进程路径都不能授予目录访问权。
        assert!(call_assets(OPEN, json!({"game":"other","task":id})).is_err());
        assert!(call_assets(OPEN, json!({"game":"zenless","task":"09007199254740993"})).is_err());
        assert!(call_assets(OPEN, json!({"game":"zenless","task":id,"path":root})).is_err());
        // 原任务号仍在库中也不能授权一个丢失安装凭据的同名目录。
        remove_fixture(&task.join(layout::RECEIPT))?;
        assert!(call_assets(INSPECT, target()).is_err());
        assert!(call_assets(OPEN, target()).is_err());
        let changed = db.execute("UPDATE game_installations SET folder=?1 WHERE game_id='zenless'", [DX12]);
        changed.context("将受管正文改为与专用资源目录重名")?;
        save_managed_receipt(&db, &task)?;
        for action in [INSPECT, OPEN] {
            assert_body_conflict(&call_assets(action, target()).unwrap_err());
        }
        Ok(())
    })
}

fn assert_dx12_listing_and_open(root: &Path, target: Value) -> anyhow::Result<()> {
    // JSON 往返必须保留引号和换行；深层模型和隐藏项不进入可见名单。
    for name in ["纹理.dds", "a\nquoted\".ini", "Pack/nested/model.buf", ".hidden"] {
        fixture(root, name, "not parsed")?;
    }
    assert_eq!(reply(INSPECT, target.clone())?, json!({"path":root,"exists":true,"entries":["Pack","a\nquoted\".ini","纹理.dds"]}));
    // 有风险的资产只阻止检查，已确认的根路径仍可在文件管理器中打开整理。
    link("../.Mod", &root.join("alias"))?;
    assert!(call_assets(INSPECT, target.clone()).is_err());
    assert_eq!(reply(OPEN, target)?, json!({"path":root}));
    Ok(())
}

#[test]
fn mod_assets_uses_an_offline_import_token_and_does_not_migrate_legacy() -> anyhow::Result<()> {
    isolated("mod_assets_uses_an_offline_import_token_and_does_not_migrate_legacy", || {
        let data = UserDirs::current().context("定位鸣潮用例的临时数据根")?.data_dir();
        let db = database(&data)?;
        let task = data.join("Game/43");
        let outside = data.join("offline-body");
        // 临时任务保留真实令牌，正文链接的目标从未创建。
        fixture(&task, ".ssmt4-import", TOKEN)?;
        link(&outside, &task.join("Body"))?;
        let sql = "INSERT INTO game_directory_imports (game_id,job_id,folder,root,root_id,channel,entry,workspace_token)
            VALUES ('wuthering-waves',43,'Body',?1,zeroblob(32),'test','Game.exe',?2)";
        let inserted = db.execute(sql, (outside.to_str().unwrap(), TOKEN));
        inserted.context("登记离线的鸣潮导入工作区")?;
        let target = || json!({"game":"wuthering-waves","task":"43"});
        let root = task.join(ACTIVE);
        assert_offline_body_conflict(&db, &root, target)?;
        db.execute("UPDATE game_directory_imports SET folder='Body'", [])?;
        // 只有旧根和两根并存都必须提示，不得创建或合并目录。
        fixture(&task, "Mods/keep.ini", "old")?;
        assert_legacy_conflict(INSPECT, target());
        assert_legacy_conflict(OPEN, target());
        assert!(!root.exists());
        // 显式创建曾被旧根挡住；手工创建是为了再验证新旧并存。
        fixture(&root, "shared.dds", "current")?;
        assert_legacy_conflict(INSPECT, target());
        assert_legacy_conflict(OPEN, target());
        let legacy = task.join("Mods/keep.ini");
        assert_eq!(fs::read_to_string(&legacy).with_context(|| format!("读取保留的旧资源 {}", legacy.display()))?, "old");
        move_fixture(&task.join(LEGACY), &task.join("backup"))?;
        // 原版仍只查看已启用的 Mod，不查看停用目录或专用 ModDX12。
        for dir in [".Mod", DX12] {
            link("missing", &task.join(dir))?;
        }
        // 未下载原版包也应能检视 Mod；安装状态不参与任务目录授权。
        assert_eq!(reply(INSPECT, target())?, json!({"path":root,"exists":true,"entries":["shared.dds"]}));
        assert_eq!(reply(OPEN, target())?, json!({"path":root}));
        // 不需要正文在线，但一个可读的同名 Mod 目录不能代替工作区令牌。
        remove_fixture(&task.join(".ssmt4-import"))?;
        assert!(call_assets(INSPECT, target()).is_err());
        assert!(call_assets(OPEN, target()).is_err());
        // 原版资源检查不恢复外部正文，也不替换其他资源树。
        assert!(task.join(DX12).symlink_metadata()?.is_symlink());
        assert!(!outside.exists());
        Ok(())
    })
}

fn assert_offline_body_conflict(db: &Connection, root: &Path, target: impl Fn() -> Value) -> anyhow::Result<()> {
    // 正文映射是否在线不能改变活动根和旧根的登记归属。
    for folder in ["mOd", "Mods"] {
        let changed = db.execute("UPDATE game_directory_imports SET folder=?1", [folder]);
        changed.context("登记与启用目录重名的离线正文")?;
        assert_body_conflict(&call_assets(INSPECT, target()).unwrap_err());
        assert_body_conflict(&call_assets(OPEN, target()).unwrap_err());
        assert_body_conflict(&mode_workspace(db, ("wuthering-waves", "43"), MigotoMode::Dx11).unwrap_err());
        assert!(!root.exists());
    }
    Ok(())
}

#[test]
fn registered_mod_operations_keep_the_managed_body() -> anyhow::Result<()> {
    isolated("registered_mod_operations_keep_the_managed_body", || {
        let data = UserDirs::current()?.data_dir();
        // 写命令需要完成生产迁移；旧库只读用例另走直接连接。
        let database = Database::open_at(&database_path(&data)?)?;
        let id = "9007199254740993";
        let task = data.join("Game").join(id);
        // 对列表、修改和已发布恢复使用同一份受管正文，以核对一致的拒绝原因。
        managed(database.read_connection()?, &task, "Mods")?;
        fixture(&task, "Mods/model/a.ini", MOD_INI)?;
        let receipt = "Mods/published/.ssmt4-mod.json";
        let content = r#"{"id":"published","name":"Example","job_id":7}"#;
        fixture(&task, receipt, content)?;
        let target = ("zenless", id);
        for operation in [json!({"kind":"list"}), json!({"kind":"change","ids":["package:published"],"action":"uninstall"})] {
            let request = json!({"game":target.0,"task":id,"operation":operation});
            assert_body_conflict(&call_assets("mods", request).unwrap_err());
        }
        for request in [json!({"game":target.0,"task":id}), json!({"game":target.0,"task":id,"id":"package:published"})] {
            assert_body_conflict(&call_assets("mod-folder", request).unwrap_err());
        }
        // 真实的旧包收据也不能授权恢复或在本体旁创建禁用目录。
        let archive = ArchivePackage::downloaded(("candidate".into(), "Example".into(), 8), (mod_zip()?, ArchiveFormat::Zip));
        assert_body_conflict(&install_archive(target, archive, || panic!("body conflict must stop before publishing")).unwrap_err());
        assert_body_conflict(&archive_published(target, "published", 7).unwrap_err());
        assert!(!task.join(ACTIVE).exists());
        assert!(!task.join(".Mod").exists());
        assert_eq!(fs::read_to_string(task.join(receipt))?, content);
        assert_eq!(fs::read_to_string(task.join("Mods/model/a.ini"))?, MOD_INI);
        Ok(())
    })
}

#[test]
fn mode_workspace_checks_its_mode_without_migrating() -> anyhow::Result<()> {
    isolated("mode_workspace_checks_its_mode_without_migrating", || {
        let data = UserDirs::current()?.data_dir();
        let mut db = database(&data)?;
        let id = "9007199254740993";
        let task = data.join("Game").join(id);
        let target = ("zenless", id);
        // 模式检查必须能借用已持有写锁的连接，不重新打开业务库。
        let tx = db.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        managed(&tx, &task, "Body")?;
        fixture(&task, "Mods/model/a.ini", MOD_INI)?;
        // Unicode 大小写与大小写混合的路径也必须按登记正文阻断所选模式。
        for (folder, blocked) in [
            ("Modſ", [true, true, false, false]),
            (".MOD", [true, false, false, false]),
            ("ShaderFixeſ", [true, true, false, false]),
            ("mOdDx12", [false, true, true, true]),
        ] {
            tx.execute("UPDATE game_installations SET folder=?1 WHERE game_id='zenless'", [folder])?;
            save_managed_receipt(&tx, &task)?;
            check_workspace_modes(&tx, target, blocked)?;
        }
        // 只预检不迁移；准备 DX11 时才把旧树原样改名。
        assert!(!task.join(ACTIVE).exists());
        assert!(!task.join(".Mod").exists());
        assert!(!task.join(DX12).exists());
        assert_eq!(fs::read_to_string(task.join("Mods/model/a.ini"))?, MOD_INI);
        tx.execute("UPDATE game_installations SET folder='Body' WHERE game_id='zenless'", [])?;
        save_managed_receipt(&tx, &task)?;
        prepare_workspace(&mode_workspace(&tx, target, MigotoMode::Dx11)?)?;
        assert!(!task.join(LEGACY).exists());
        assert_eq!(fs::read_to_string(task.join("Mod/model/a.ini"))?, MOD_INI);
        Ok(())
    })
}

fn check_workspace_modes(db: &Connection, target: (&str, &str), blocked: [bool; 4]) -> anyhow::Result<()> {
    let modes = [MigotoMode::Dx11, MigotoMode::WwmiDx12, MigotoMode::Dx12, MigotoMode::Zzmidx12];
    for (mode, blocked) in modes.into_iter().zip(blocked) {
        let workspace = mode_workspace(db, target, mode);
        if blocked {
            assert_body_conflict(&workspace.unwrap_err());
        } else {
            drop(workspace?);
        }
    }
    Ok(())
}

fn assert_legacy_conflict(action: &str, target: Value) {
    let error = call_assets(action, target).unwrap_err();
    let issue = crate::UiIssue::from_io(&error).expect("legacy directory has a translatable business error");
    assert_eq!(issue.code, "MOD_ASSETS_LEGACY_CONFLICT");
    assert!(issue.params.is_empty());
}

#[test]
fn mod_assets_refuses_nonordinary_descendants_and_replaced_roots() -> anyhow::Result<()> {
    let data = tempfile::tempdir().context("创建资源树替换用例的数据根")?;
    let task = data.path().join("Game/42");
    let root = task.join(DX12);
    let nested = root.join("Pack");
    fs::create_dir_all(&nested).with_context(|| format!("创建嵌套资源包夹具 {}", nested.display()))?;
    let target = Target { game: "fixture".into(), task: "42".into() };
    let directory = File::open(&task).with_context(|| format!("固定资源任务夹具 {}", task.display()))?;
    let workspace = Workspace { data: data.path(), target: &target, task: directory, leaf: DX12 };
    let held = workspace.root().context("打开初始 ModDX12 夹具")?.expect("fixture has ModDX12");
    let outside = tempfile::tempdir().context("创建位于所选资源树之外的链接目标")?;
    // 即便链接藏在普通包目录内，也不能将其当作通过检查的资源目录。
    link(outside.path(), &nested.join("link"))?;
    assert!(scan(&held, Some(&mut Vec::new())).is_err());
    remove_fixture(&nested.join("link"))?;
    // 套接字有目录项，但不是普通资产，即使未尝试读取内容也必须拒绝。
    let special = nested.join("socket");
    let socket = UnixListener::bind(&special).with_context(|| format!("创建特殊节点夹具 {}", special.display()))?;
    assert!(scan(&held, None).is_err());
    drop(socket);
    remove_fixture(&special)?;
    // 拒绝无法往返 JSON 的名字，而不是将它与合法的替换字符名称混淆。
    let bad = root.join(OsString::from_vec(vec![0xff]));
    let created = File::create(&bad);
    created.with_context(|| format!("创建非 UTF-8 名称夹具 {bad:?}"))?;
    assert!(scan(&held, Some(&mut Vec::new())).is_err());
    remove_fixture(&bad)?;
    // 交给文件管理器的是经过核对的路径，不能替换成链接或新的同名真实目录。
    move_fixture(&root, &task.join("old"))?;
    link(outside.path(), &root)?;
    // 新链接仍指向可用目录，不应被当成原句柄的同名重新打开。
    assert!(workspace.verify(Some(&held)).is_err());
    remove_fixture(&root)?;
    fs::create_dir(&root).with_context(|| format!("创建同名替换目录 {}", root.display()))?;
    assert!(workspace.verify(Some(&held)).is_err());
    Ok(())
}
