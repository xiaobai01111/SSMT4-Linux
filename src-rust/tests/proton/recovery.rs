//! 已提交的组件登记在类别锁和发布崩溃后仍可独立核对。
//! 夹具使用真实宿主进程、目录锁和 SQLite 事务边界。

use super::{by_id, cli, database, discovery, helper, isolated, json, migrate_database, old_bundle, relocate};
use std::{
    fs, io,
    os::unix::{fs::MetadataExt, process::ExitStatusExt},
    path::Path,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};
use tempfile::tempdir;

#[test]
fn busy_library_local_reads_only_committed_rows() -> io::Result<()> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let data = home.join(".SSMT4-Linux");
    let published = data.join("Proton");
    let existing = published.join("Family/v0");
    discovery::tool(&existing)?;
    old_bundle(&existing, "proton", "id='committed'\nfamily='Family'\nversion='v0'\n")?;
    assert!(by_id(&cli(home, "ui-proton", &["local"])?, "committed").is_some());
    // 新样本已具备同样的离线迁入凭据，唯一区别是竞争发生前尚未提交。
    let old = data.join("proton/busy");
    discovery::tool(&old)?;
    old_bundle(&old, "proton", "id='busy'\nfamily='Family'\nversion='v1'\n")?;
    let lock = fs::File::open(&published)?;
    lock.lock()?;
    // 持锁读请求不能卡在 worker 后面，也不能把半成品作为普通 Proton 再发现。
    let mut child = helper(home, home).arg("local").stdout(Stdio::piped()).spawn()?;
    // 用有界等待防止争锁回归挂起整个测试进程；成功路径在未释放锁时取得结果。
    let deadline = Instant::now() + Duration::from_secs(8);
    while child.try_wait()?.is_none() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
    }
    if child.try_wait()?.is_none() {
        child.kill()?;
        child.wait()?;
        return Err(io::Error::other("本地快照等待类别锁"));
    }
    let list = json(child.wait_with_output()?)?;
    assert!(by_id(&list, "busy").is_none());
    assert_eq!(by_id(&list, "committed").unwrap()["path"].as_str(), existing.to_str());
    assert!(old.is_dir());
    // 释放类别锁后再读，老树仍可通过正常迁移进入本地列表。
    drop(lock);
    assert!(by_id(&cli(home, "ui-proton", &["local"])?, "busy").is_some());
    Ok(())
}

#[test]
fn migrated_rename_survives_sigkill_before_final_transaction() -> Result<(), Box<dyn std::error::Error>> {
    let temp = tempdir()?;
    let home = temp.path();
    migrate_database(home)?;
    let db = database(home)?;
    let old = home.join(".SSMT4-Linux/proton/stable");
    discovery::tool(&old)?;
    old_bundle(&old, "proton", "id='stable'\nfamily='Family'\nversion='1'\n")?;
    let inode = fs::metadata(&old)?.ino();
    // 回调只由 libtest 子进程注册；改名后的数据库事务在这个切点仍未提交。
    db.execute_batch(
        "CREATE TRIGGER fixture_cut BEFORE INSERT ON managed_installations
        WHEN NEW.release_id='stable' BEGIN SELECT fixture_checkpoint(); END",
    )?;
    kill_at_checkpoint(home)?;
    // 独立连接仍找不到安装行，证实下一轮展示必须来自恢复，而非上一轮提交。
    assert!(!old.exists());
    let count = || db.query_row("SELECT count(*) FROM managed_installations WHERE release_id='stable'", [], |r| r.get::<_, i64>(0));
    assert_eq!(count()?, 0);
    // 下一进程只凭固定目标和操作身份补登记，不能要求还存在原始目录或归档。
    db.execute_batch("DROP TRIGGER fixture_cut")?;
    let target = home.join(".SSMT4-Linux/Proton/Family/1");
    let intact = home.join("保留原树");
    relocate(&target, &intact)?;
    discovery::tool(&target)?;
    let marker = ".ssmt4-proton.toml";
    fs::copy(intact.join(marker), target.join(marker))?;
    // 另一棵树即使负载和收据逐字相同，也不能抢在未完成的迁入意图前获授权。
    let replacement = fs::metadata(&target)?.ino();
    assert_ne!(replacement, inode);
    let blocked = cli(home, "ui-proton", &["local"])?;
    assert!(by_id(&blocked, "stable").is_none());
    assert!(cli(home, "ui-proton", &["remove", "stable"]).is_err());
    assert_eq!(fs::metadata(&target)?.ino(), replacement);
    assert_eq!(count()?, 0);
    // 保留被拒绝的副本以免同名重建复用 inode，再归还原树供重放。
    relocate(&target, &home.join("未接管的副本"))?;
    relocate(&intact, &target)?;
    let list = cli(home, "ui-proton", &["local"])?;
    assert_eq!(by_id(&list, "stable").unwrap()["missing"], false);
    assert_eq!(fs::metadata(home.join(".SSMT4-Linux/Proton/Family/1"))?.ino(), inode);
    assert_eq!(count()?, 1);
    assert_eq!(cli(home, "ui-proton", &["local"])?, list);
    assert_eq!(count()?, 1);
    Ok(())
}

fn kill_at_checkpoint(home: &Path) -> io::Result<()> {
    // 启动的正是安装宿主的测试入口，不是用改写数据库来模拟改名成功。
    let mut child = isolated(Command::new(std::env::current_exe()?), home, home)
        .args(["--exact", "install_host::at_commit", "--nocapture"])
        .env("SSMT4_CHECKPOINT_CHILD", "1")
        .env_remove("SSMT4_CHECKPOINT_REMOVE")
        .stdin(Stdio::piped())
        .spawn()?;
    let reached = home.join("checkpoint.reached");
    // 等真实子进程确认碰到事务切点，避免用固定时长猜测 rename 已完成。
    let deadline = Instant::now() + Duration::from_secs(15);
    while !reached.exists() && Instant::now() < deadline && child.try_wait()?.is_none() {
        thread::sleep(Duration::from_millis(20));
    }
    child.kill()?;
    assert_eq!(child.wait()?.signal(), Some(9));
    assert!(reached.exists());
    Ok(())
}
