//! 隔离 HOME 中启动真实助手，独立检查 SQLite 阶段与活动目录，不依赖进程缓存。

use super::{App, save, success};
use rusqlite::Connection;
use serde_json::{Value, json};
use std::{
    fs, io,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
    time::{Duration, Instant},
};

// 进程失败时保留 stderr 的诊断，不将错误输出误解为空快照。
fn receipt(app: &App, args: &[&str]) -> io::Result<Value> {
    let bytes = success(app.command().args(args).output()?)?;
    Ok(serde_json::from_slice(&bytes)?)
}

// 新连接不触发助手的引导代码，能独立观测前一个进程提交的状态。
fn phase(app: &App) -> io::Result<String> {
    let path = app.home.path().join(".SSMT4-Linux/config/ssmt4.sqlite3");
    let db = Connection::open(path).map_err(io::Error::other)?;
    let state = db.query_row("SELECT phase FROM resource_ledger", [], |r| r.get(0));
    state.map_err(io::Error::other)
}

// 在同一文件系统移动目录，保留 inode 和内容以模拟用户移走、放回以及整树切换。
fn move_tree(source: impl AsRef<Path>, target: impl AsRef<Path>) -> io::Result<()> {
    let (from, to) = (source.as_ref(), target.as_ref());
    let moved = fs::rename(from, to);
    moved.map_err(|e| io::Error::new(e.kind(), format!("{} → {}：{e}", from.display(), to.display())))
}

fn assert_missing(app: &App) -> io::Result<()> {
    // 桌面快照不应暴露旧游戏登记；目录必须是当前布局的绝对地址。
    let boot = receipt(app, &["storage-bootstrap"])?;
    assert_eq!(boot["resourceMissing"], true);
    let state = receipt(app, &["resource-update", "desktop-status"])?;
    // 回执的缺失标志必须描述当前活动对象，不能从旧游戏登记反推就绪。
    assert_eq!(state["missing"], true);
    assert_eq!(Path::new(state["directory"].as_str().unwrap()), app.active(""));
    assert_eq!(state["local"]["resources"], json!({}));
    assert_eq!(state["localGames"], json!({}));
    assert_eq!(phase(app)?, "missing");
    Ok(())
}

#[test]
fn missing_root_allows_startup_and_readopts_only_a_complete_tree() -> io::Result<()> {
    let app = App::new()?;
    let boot = receipt(&app, &["storage-bootstrap"])?;
    assert_ne!(boot["resourceMissing"], true);
    // 保留真实发布账本作还原后的基线，不从测试模板重新生成。
    let original = app.status()?;
    let backup = app.home.path().join("saved-resource");
    move_tree(app.active(""), &backup)?;
    assert_missing(&app)?;
    assert_eq!(success(app.command().output()?)?, b"Hello, world!\n");
    assert_eq!(receipt(&app, &["resource-update", "games"])?, json!([]));
    // 打开不同的设置页也不能播种哪怕一个子目录，否则随后无法安全整根发布。
    for args in [["resource-update", "status"], ["ui-version", "read"], ["ui-proton", "remote"]] {
        assert!(!app.command().args(args).output()?.status.success(), "{args:?}");
    }
    assert!(fs::read_dir(app.active(""))?.next().is_none());
    // 人工还原正在复制时可能暂时只存在一份总索引。继续降级，不编造账本。
    fs::create_dir(app.active("resource"))?;
    fs::copy(backup.join(super::INDEX), app.active(super::INDEX))?;
    assert_missing(&app)?;
    assert!(!app.active("resource/package.toml").try_exists()?);
    move_tree(app.active(""), app.home.path().join("partial"))?;
    move_tree(&backup, app.active(""))?;
    assert_eq!(app.status()?, original);
    assert_eq!(phase(&app)?, "ready");
    assert_ne!(receipt(&app, &["storage-bootstrap"])?["resourceMissing"], true);
    Ok(())
}

/// 非空、链接和权限错误都不满足 ready -> missing 的判据。
#[test]
fn nonempty_and_linked_roots_cannot_mark_a_ready_installation_missing() -> io::Result<()> {
    let app = App::new()?;
    app.status()?;
    // 去掉空组件：测试代码删除末级链接时不对链接本身做目录解引用。
    let root = app.home.path().join(".SSMT4-Linux/resource");
    let backup = app.home.path().join("valid");
    move_tree(&root, &backup)?;
    symlink(&backup, &root)?;
    assert!(!app.command().arg("storage-bootstrap").output()?.status.success());
    fs::remove_file(&root)?;
    fs::create_dir(&root)?;
    if !rustix::process::geteuid().is_root() {
        // 无权限枚举不是空目录；恢复权限后数据库仍须是此前的 ready。
        fs::set_permissions(&root, fs::Permissions::from_mode(0o000))?;
        let blocked = app.command().arg("storage-bootstrap").output()?;
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700))?;
        assert!(!blocked.status.success());
    }
    let marker = root.join(".user-file");
    save(&marker, b"unrelated")?;
    assert!(!app.command().arg("storage-bootstrap").output()?.status.success());
    let preserved = fs::read(&marker)?;
    // 普通非空目录不能降级为缺失；此阶段 SQLite 还应保持原登记。
    assert_eq!(preserved, b"unrelated");
    assert_eq!(phase(&app)?, "ready");
    Ok(())
}

#[test]
fn a_linked_recovery_area_cannot_redirect_missing_state_updates() -> io::Result<()> {
    let app = App::new()?;
    app.status()?;
    let records = app.home.path().join(".SSMT4-Linux/cache/resource");
    let saved = app.home.path().join("saved-records");
    let outside = app.home.path().join("outside");
    fs::create_dir(&outside)?;
    move_tree(&records, &saved)?;
    symlink(&outside, &records)?;
    move_tree(app.active(""), app.home.path().join("complete"))?;
    // 只有安全打开活动恢复区才能把已就绪安装标记为缺失，不能借链接在别处产生记录。
    assert!(!app.command().arg("storage-bootstrap").output()?.status.success());
    assert_eq!(phase(&app)?, "ready");
    assert_eq!(fs::read_dir(&outside)?.count(), 0);
    fs::remove_file(&records)?;
    move_tree(&saved, &records)?;
    // 归还真正的记录目录后才能重检缺失状态，避免把此前的拒绝视为永久错误。
    assert_missing(&app)
}

fn has_open_root(pid: u32, root: &Path) -> io::Result<bool> {
    for fd in fs::read_dir(format!("/proc/{pid}/fd"))? {
        // 临时文件可能刚好关闭，目录句柄则一直保留到 lock 返回。
        match fd?.path().read_link() {
            Ok(path) if path == root => return Ok(true),
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    Ok(false)
}

#[test]
fn waiter_reopens_the_active_inode_after_a_whole_tree_rename() -> io::Result<()> {
    let app = App::new()?;
    let original = app.status()?;
    let root = app.active("");
    let backup = app.home.path().join("complete");
    move_tree(&root, &backup)?;
    fs::create_dir(&root)?;
    let old = fs::File::open(&root)?;
    old.lock()?;
    // 保留旧 inode 上的锁，让助手在读取账本前经历一次路径指向变更。
    let child = app.command().args(["resource-update", "status"]).spawn()?;
    // 观察子进程已经打开的旧根，比固定休眠可靠。父锁强制它不能先读数据库标志。
    let deadline = Instant::now() + Duration::from_secs(5);
    let observed = loop {
        if has_open_root(child.id(), &root)? {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // 使用内核对空目录的原子改名，不在子进程读取期间复制文件。
    move_tree(&backup, &root)?;
    drop(old);
    let resumed = success(child.wait_with_output()?)?;
    assert!(observed, "子进程应先持有旧根句柄");
    assert_eq!(serde_json::from_slice::<Value>(&resumed)?, original);
    Ok(())
}
