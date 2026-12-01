//! 临时库与外部目录验证授权换代和重开；不靠实际发行资源或当前用户目录。

use super::{check_external_update_idle, store};
use crate::server::{
    database::Database,
    game_install::{
        external_update,
        manifest::{Asset, Hash, Install, Plan},
    },
};
use std::{fs::File, io, path::Path};

const GAME: (&str, i64) = ("fixture", 71);
const OLD: &str = "234567890abcdef1234567890abcdef1";
const NEW: &str = "1234567890abcdef1234567890abcdef";

// 临时库走真实迁移，覆盖辅助进程重新打开之后的触发器和检查约束。
fn database(path: &Path) -> io::Result<Database> {
    let db = Database::open_at(path).map_err(io::Error::other)?;
    // 仅需要数据库中的导入代次；不会创建这个虚拟路径或接触开发者磁盘上的游戏。
    let conn = db.read_connection().map_err(io::Error::other)?;
    let sql = "INSERT INTO game_directory_imports(game_id,job_id,folder,root,root_id,channel,entry,workspace_token)
        VALUES(?1,?2,'Fixture','/nonexistent-fixture',zeroblob(32),'cn','game.exe',?3)";
    let _registered = conn.execute(sql, rusqlite::params![GAME.0, GAME.1, OLD]).map_err(io::Error::other)?;
    Ok(db)
}

// 只提供从未存在的普通目标，无需访问假服务器，也不写入外部文件。
fn plan() -> Plan {
    // 让第二页只有一项，区分按固定页大小取数和重放第一页的错误。
    let assets = (0..101)
        .map(|i| Asset {
            path: format!("file-{i:03}.exe"),
            urls: vec!["https://example.test".into()],
            size: 1,
            hash: Hash::Sha256("b".repeat(64)),
        })
        .collect();
    Plan {
        game_id: GAME.0.into(),
        folder: "Fixture".into(),
        revision: "a".repeat(64),
        required_launcher: None,
        prefix_launcher: None,
        channel: "cn".into(),
        quality: "hd".into(),
        version: "2.0".into(),
        entry: "file-000.exe".into(),
        assets,
        install: Install::Files {},
        total_size: 101,
        target_sha256: "c".repeat(64),
    }
}

fn ready(db: &mut Database, root: &Path, token: &str) -> io::Result<()> {
    let plan = plan();
    let mut delta = external_update::scan(&File::open(root)?, &plan, &mut |_, _, _, _, _| {})?;
    // 使用真实比较结果构造页：第 101 项必须保留原路径和类型，而不是重复页首。
    let cache = store::Cache { id: 80, directory: [1; 16], sha256: "d".repeat(64), assets: std::mem::take(&mut delta.assets) };
    store::begin(db, GAME, (token, &plan.quality))?;
    store::checked(db, (token, &plan), (&delta, Some(&cache)))
}

#[test]
fn interrupted_publication_retains_exact_token_and_page() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("launcher.sqlite3");
    let mut db = database(&path)?;
    ready(&mut db, temp.path(), OLD)?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    store::authorize(conn, GAME, OLD)?;
    store::mark_publishing(conn, OLD)?;
    // 关闭独占连接模拟宿主退出，不执行 worker，因此不存在自动恢复的内存槽。
    db.shutdown().map_err(io::Error::other)?;
    let db = Database::open_at(&path).map_err(io::Error::other)?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    store::restore(conn)?;
    let summary = store::summary(conn, GAME)?.ok_or_else(super::stale)?;
    assert_eq!((summary.phase.as_str(), summary.token.as_str(), summary.download_bytes), ("interrupted", OLD, 101));
    assert!(check_external_update_idle(conn, GAME.0).is_err());
    let page = store::page(conn, summary, 100)?;
    assert_eq!(page.total, 101);
    assert_eq!(page.items.iter().map(|f| (&*f.path, f.kind)).collect::<Vec<_>>(), [("file-100.exe", "add")]);
    // 即使预览仍在，确认必须继续使用之前发出的令牌。
    assert!(store::authorize(conn, GAME, NEW).is_err());
    store::authorize(conn, GAME, OLD)?;
    // 重试读取持久的序号和路径，不从当前树猜测需要重放哪些外部写入。
    let (_, delta, publication) = store::load(conn, OLD)?;
    assert_eq!((delta.changes[100].path.as_str(), delta.assets[100], publication), ("file-100.exe", 100, true));
    Ok(())
}

#[test]
fn recheck_and_renamed_binding_reject_earlier_authorization() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let mut db = database(&temp.path().join("launcher.sqlite3"))?;
    ready(&mut db, temp.path(), OLD)?;
    ready(&mut db, temp.path(), NEW)?;
    let conn = db.read_connection().map_err(io::Error::other)?;
    assert!(store::authorize(conn, GAME, OLD).is_err());
    // 更正又改回也不是旧预览的许可；重复绑定相同入口则不需要另一次检查。
    let sql = "UPDATE game_directory_imports SET entry=?1 WHERE game_id=?2";
    let _changed = conn.execute(sql, ("renamed.exe", GAME.0)).map_err(io::Error::other)?;
    let _changed_back = conn.execute(sql, ("game.exe", GAME.0)).map_err(io::Error::other)?;
    assert!(store::authorize(conn, GAME, NEW).is_err());
    assert!(store::summary(conn, GAME)?.is_none());
    Ok(())
}
