//! 在 SQLite 提交屏障上注入真实失败，再关闭连接重开；未修改生产代码或固定返回值。

use super::*;
use crate::server::game_install::registry::check_removal_relocation;

impl Fixture {
    // 触发器只破坏选中的事务，已经提交的写入和磁盘操作仍由生产状态机处理。
    fn block(&mut self, event: &str) -> Result<()> {
        let sql = format!("CREATE TRIGGER cut {event} BEGIN SELECT RAISE(ABORT,'fixture crash barrier'); END");
        self.db.connection()?.execute_batch(&sql)?;
        Ok(())
    }

    fn unblock(&mut self) -> Result<()> {
        self.db.connection()?.execute_batch("DROP TRIGGER cut")?;
        Ok(())
    }

    // 读取本次请求的随机隔离名，不用遍历猜测“第一个隐藏目录”。
    fn quarantine(&mut self) -> Result<PathBuf> {
        let token: String =
            self.db.connection()?.query_row("SELECT token FROM game_removals WHERE job_id=9", [], crate::server::database::first_column)?;
        Ok(self.root().join(format!(".ssmt4-remove-{token}")))
    }
}

#[test]
fn renamed_body_replays_only_after_replacement_is_moved_away() -> Result<()> {
    isolated!(renamed_body_replays_only_after_replacement_is_moved_away);
    let mut f = Fixture::new()?;
    f.archive()?;
    f.block("BEFORE UPDATE OF phase ON game_removals WHEN OLD.phase='prepared'")?;
    assert!(f.uninstall().is_err());
    let hidden = f.quarantine()?;
    // 事务失败点位于改名同步之后，尚未进入清空阶段。旧数据与凭据都还在。
    assert!(!f.body().try_exists()?);
    expect_file(hidden.join("save/keep"), b"original")?;
    assert_eq!(f.remaining()?, (1, 1, 1));
    // 有短期 inode 凭据时不允许迁移；仅在完成注销后才释放这项阻挡。
    assert!(check_removal_relocation(f.db.read_connection()?).is_err());
    let mut f = f.restart()?;
    f.unblock()?;
    fs::create_dir(f.body())?;
    sample(&f.body().join("keep"), b"replacement")?;
    assert!(f.uninstall().is_err());
    expect_file(f.body().join("keep"), b"replacement")?;
    // 让出原名后仍只能处理已改名的同一棵树，不能用新目录取代它。
    relocate(&f.body(), &f.root().join("replacement"))?;
    f.uninstall()?;
    assert!(!hidden.try_exists()?);
    assert_eq!(f.remaining()?, (0, 0, 1));
    check_removal_relocation(f.db.read_connection()?)?;
    Ok(())
}

#[test]
fn final_commit_failure_keeps_registration_and_does_not_clean_replacement() -> Result<()> {
    isolated!(final_commit_failure_keeps_registration_and_does_not_clean_replacement);
    let mut f = Fixture::new()?;
    f.archive()?;
    f.block("BEFORE DELETE ON game_installations")?;
    assert!(f.uninstall().is_err());
    let hidden = f.quarantine()?;
    // 目录已经底层删除，最后的发布事务失败仍须保留原登记可供重试。
    assert!(!f.body().try_exists()? && !hidden.try_exists()?);
    assert_eq!(f.remaining()?, (1, 1, 1));
    let mut f = f.restart()?;
    f.unblock()?;
    // 即使在同一隔离名建了另一个目录，也不能因数据库写失败再递归一次。
    fs::create_dir(&hidden)?;
    sample(&hidden.join("keep"), b"not ours")?;
    assert!(f.uninstall().is_err());
    expect_file(hidden.join("keep"), b"not ours")?;
    relocate(&hidden, &f.root().join("other"))?;
    f.uninstall()?;
    assert_eq!(f.remaining()?, (0, 0, 1));
    Ok(())
}

#[test]
fn missing_isolated_tree_is_not_evidence_of_finished_cleanup() -> Result<()> {
    isolated!(missing_isolated_tree_is_not_evidence_of_finished_cleanup);
    let mut f = Fixture::new()?;
    f.archive()?;
    f.block("BEFORE UPDATE OF phase ON game_removals WHEN OLD.phase='detached'")?;
    assert!(f.uninstall().is_err());
    let hidden = f.quarantine()?;
    let elsewhere = f.root().join("original");
    relocate(&hidden, &elsewhere)?;
    let mut f = f.restart()?;
    f.unblock()?;
    // 没有已提交的 empty 阶段时，即使两个路径都空，也不能解除登记。
    assert!(f.uninstall().is_err());
    assert_eq!(f.remaining()?, (1, 1, 1));
    relocate(&elsewhere, &hidden)?;
    f.uninstall()?;
    assert_eq!(f.remaining()?, (0, 0, 1));
    Ok(())
}

#[test]
fn failed_first_commit_replays_tracked_deletion() -> Result<()> {
    isolated!(failed_first_commit_replays_tracked_deletion);
    let mut f = Fixture::new()?;
    let (change, value) = f.stage_archive()?;
    metadata::finish(Some(change), Some(&value))?;
    // 延迟外键检查保证恢复凭据和卸载意图都已写入，实际失败发生在首笔 COMMIT。
    f.db.connection()?.execute_batch(
        "CREATE TABLE fixture_commit_guard(
            job_id INTEGER REFERENCES game_installations(job_id) DEFERRABLE INITIALLY DEFERRED
         );
         CREATE TRIGGER cut AFTER INSERT ON game_removals BEGIN
            INSERT INTO fixture_commit_guard VALUES(99);
         END;",
    )?;
    let error = f.uninstall().unwrap_err();
    assert!(error.to_string().contains("提交数据库事务"), "{error}");
    expect_file(f.body().join("save/keep"), b"original")?;
    assert_eq!(f.remaining()?, (1, 0, 1));
    // 业务库回滚不撤回独立恢复库的准备凭据；重试应从这份待确认记录继续。
    let key = f.key();
    let target = (install_recovery::KIND, key.as_str());
    assert!(metadata::prepared_deletion(target.0, target.1)?.is_some());
    f.db.connection()?.execute_batch("DROP TRIGGER cut; DROP TABLE fixture_commit_guard;")?;
    let mut f = f.restart()?;
    f.uninstall()?;
    assert_eq!(f.remaining()?, (0, 0, 1));
    assert!(metadata::prepared_deletion(target.0, target.1)?.is_none());
    // 原安装若再出现，也不能把已确认的可信删除当成未跟踪的键。
    assert!(metadata::prepare_deletion(target, || Ok(value)).is_err());
    Ok(())
}

#[test]
fn pending_or_trusted_registration_cannot_bypass_recovery_validation() -> Result<()> {
    isolated!(pending_or_trusted_registration_cannot_bypass_recovery_validation);
    let mut f = Fixture::new()?;
    let (change, value) = f.stage_archive()?;
    // 尚未确认的安装凭据不能被卸载覆盖，也不能让卸载绕过可信前态检查。
    assert!(f.uninstall().is_err());
    assert_eq!(f.remaining()?, (1, 0, 1));
    metadata::finish(Some(change), Some(&value))?;
    // 只移除原件登记，保留本体归属，以区分卸载授权与恢复前态校验。
    let removed = f.db.connection()?.execute("DELETE FROM game_installed_metadata", [])?;
    assert_eq!(removed, 1);
    assert!(f.uninstall().is_err());
    assert_eq!(f.remaining()?, (1, 0, 1));
    expect_file(f.body().join("save/keep"), b"original")?;
    Ok(())
}
