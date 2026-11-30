//! 用真实日志与正文验证不能消解的现场与可离线完成的下载。

use super::super::Integrity;
use super::super::integrity::hash_bytes;
use super::tests::{assert_file_bytes, reopen_store, write_fixture};
use super::*;
use std::fs;
use std::path::PathBuf;

// 全部冲突场景使用同一文件长度，判据还需考虑身份和存在组合。
const PAYLOAD: &[u8] = b"archive";

// 保留下载产生的 fd，同时让恢复逻辑自行打开日志中的路径。
pub(super) struct Fixture {
    pub(super) root: tempfile::TempDir,
    pub(super) database: TransferJournal,
    pub(super) target: Target,
    pub(super) stage: Stage,
    pub(super) key: Generation,
}

impl Fixture {
    pub(super) fn new() -> io::Result<Self> {
        // 暂存在目标卷，恢复日志保存在另一个私有目录。
        let root = tempfile::tempdir()?;
        let desktop = root.path().join("external");
        fs::create_dir(&desktop)?;
        let database = super::tests::new_cache(root.path())?;
        let target = Target::anchor(&desktop.join("payload"))?;
        // 可信整哈希可验证离线恢复后仍标记为已校验。
        let mut spec = DownloadSpec::new("https://example.test/archive", target.path());
        spec.sha256 = Some(hash_bytes(PAYLOAD));
        spec.sources.push("https://mirror.test/archive".into());
        let task = database.reserve(&target, &spec, None)?;
        // 活动文件身份只有成功同步目录之后才记入日志。
        let stage = Stage::allocate(&target)?;
        let key = database.register_stage(Generation::initial(task), &stage)?;
        stage.write_at(0, PAYLOAD)?;
        Ok(Self { root, database, target, stage, key })
    }

    pub(super) fn recorded_publication(&self) -> io::Result<()> {
        self.database.set_phase(self.key, Change { phase: Phase::Verifying, intent: None, error: None })?;
        // 持久发布意图没有创建最终名称。
        // 由测试自行选择下一个文件系统动作。
        self.database.prepare_publication(
            self.key,
            &self.stage,
            Publication { length: PAYLOAD.len() as u64, digest: hash_bytes(PAYLOAD), integrity: Integrity::Verified },
        )
    }

    // 仅测试用路径，生产重开由固定父目录的描述符执行。
    pub(super) fn staged(&self) -> PathBuf {
        self.root.path().join("external").join(self.stage.name()).join("data")
    }

    // 第二次启动不能重新尝试占用目标或销毁用户文件。
    fn verify_conflict(&self, keep_target: bool) -> io::Result<()> {
        let once = self.database.recover()?;
        let twice = self.database.recover()?;
        assert_eq!(once[0].phase, Phase::RecoveryConflict);
        assert_eq!(twice[0].phase, Phase::RecoveryConflict);
        assert!(twice[0].error.is_some());
        assert_eq!(self.target.path().exists(), keep_target);
        Ok(())
    }
}

/// 两个名字同时存在不满足无覆盖发布的前提。
#[test]
fn both_names_present_are_preserved_as_conflict() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.recorded_publication()?;
    // 内容完全相同也不能据此接管调用者已经拥有的独立文件。
    write_fixture(fixture.target.path(), PAYLOAD)?;
    fixture.verify_conflict(true)?;
    assert!(fixture.staged().exists());
    Ok(())
}

#[test]
fn both_names_missing_are_held_for_manual_recovery() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.recorded_publication()?;
    // 原来的文件描述符仍在本进程。
    // 恢复只使用日志与真实名称重开。
    fs::remove_file(fixture.staged())?;
    fixture.verify_conflict(false)
}

/// 复用真实 SHA-256 校验，发布后文件字节和记录必须一致。
#[test]
fn completed_range_layout_can_be_published_without_reconnecting() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let layout = RangeLayout {
        source_index: 0,
        final_url: "https://example.test/archive".into(),
        strong_etag: Some("\"fixed\"".into()),
        length: PAYLOAD.len() as u64,
        chunk_size: PAYLOAD.len() as u32,
    };
    fixture.database.begin_ranges(fixture.key, (&layout, None))?;
    let inserted = fixture.database.checkpoint(fixture.key, fixture.stage.file(), Block { offset: 0, bytes: PAYLOAD })?;
    assert!(inserted);
    // 尚未记顺序 EOF 或发布意图。完整确认集合可独立驱动离线发布。
    let result = fixture.database.recover()?;
    assert_eq!(result[0].phase, Phase::Completed);
    assert_eq!(result[0].publication.unwrap().integrity, Integrity::Verified);
    let actual = fs::read(fixture.target.path())?;
    assert_eq!(actual, PAYLOAD);
    Ok(())
}

/// CAS 拒绝旧代回执，新连接可以重建相同的源级和单元级 deadline。
#[test]
fn retry_budget_survives_reopen_and_rejects_older_state() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let mut ledger = RetryState {
        used: 3,
        exhausted: false,
        exhaustion_reason: None,
        active_source: 1,
        first_source: 0,
        units: vec![UnitRetry { source: 1, unit: RetryUnit::Block(7), attempts: 2, observed_retries: 1, issued: false, utc_ms: 400 }],
        sources: vec![SourceCooldown { source: 0, utc_ms: Some(500) }],
        failures: vec![SourceFailure { source: 0, detail: "来源不可用".into(), recoverable: true }],
    };
    fixture.database.save_retry(fixture.key, &ledger)?;
    let same = reopen_store(fixture.root.path());
    assert_eq!(same.load_retry(fixture.key)?, ledger);
    assert!(same.save_retry(fixture.key, &RetryState::default()).is_err());
    ledger.units.clear();
    same.save_retry(fixture.key, &ledger)?;
    // 完成单元只移除该行。下次尝试仍看到累计预算和服务器退避。
    assert_eq!(fixture.database.load_retry(fixture.key)?, ledger);
    Ok(())
}

/// 用户取消恰好发生在网络 EOF 之后时，数据仍可同步，但发布意图不能提交。
#[test]
fn eof_during_cancellation_converges_to_cancelled() -> io::Result<()> {
    let fixture = Fixture::new()?;
    fixture.database.set_phase(fixture.key, Change { phase: Phase::Cancelling, intent: Some(Intent::Cancel), error: None })?;
    fixture.database.record_eof(fixture.key, fixture.stage.file(), PAYLOAD.len() as u64)?;
    let recovered = fixture.database.recover()?;
    assert_eq!(recovered[0].phase, Phase::Cancelled);
    assert!(!fixture.target.path().exists());
    // 取消时保留有身份的暂存，稍后的启动保持同一个终态。
    assert!(fixture.staged().exists());
    Ok(())
}

/// 无失败预算的首发仍需在发送前登记。
/// 非法的空预约不会覆写已派状态。
#[test]
fn dispatched_first_attempt_is_preserved_without_charging_initial_budget() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let mut pending = RetryState {
        units: vec![UnitRetry { source: 0, unit: RetryUnit::Probe, attempts: 0, observed_retries: 0, issued: true, utc_ms: 123 }],
        ..Default::default()
    };
    fixture.database.save_retry(fixture.key, &pending)?;
    let recovered = reopen_store(fixture.root.path()).load_retry(fixture.key)?;
    assert_eq!(recovered, pending);
    // 状态清理必须保留真实的已消耗次数，不能留下没有派工证据的空预约行。
    pending.units[0].issued = false;
    // 回滚按事务恢复原记录，不能在重启后把未回执请求当成从未发出。
    assert!(fixture.database.save_retry(fixture.key, &pending).is_err());
    assert_eq!(fixture.database.load_retry(fixture.key)?, recovered);
    Ok(())
}

#[test]
fn a_retry_journal_from_an_older_generation_cannot_restore_spent_budget() -> io::Result<()> {
    let fixture = Fixture::new()?;
    let key = fixture.key;
    let dir = fixture.database.dir(key.task)?;
    let previous = fs::read(dir.join(format!("retry-{}.json", key.number)))?;
    // 先提交已消费预算，再切换暂存代；
    // 新一代必须继承预算而不是恢复旧余额。
    let spent = RetryState { used: 1, ..Default::default() };
    fixture.database.save_retry(key, &spent)?;
    let stage = Stage::allocate(&fixture.target)?;
    let successor = fixture.database.register_stage(key, &stage)?;
    assert_eq!(fixture.database.load_retry(successor)?, spent);
    assert!(fixture.database.save_retry(key, &RetryState::default()).is_err());
    let current = dir.join(format!("retry-{}.json", successor.number));
    // 回放的是校验完整的旧日志；拒绝读取不能顺便销毁冲突证据。
    write_fixture(&current, &previous)?;
    assert!(reopen_store(fixture.root.path()).load_retry(successor).is_err());
    assert_file_bytes(current, &previous)?;
    Ok(())
}

#[test]
fn resetting_spent_retries_before_ack_leaves_the_network_pause_crash_safe() -> io::Result<()> {
    let fx = Fixture::new()?;
    let db = &fx.database;
    let key = fx.key;
    let cooldown = SourceCooldown { source: 1, utc_ms: Some(4_000_000_000_000) };
    let spent = RetryState { used: 12, active_source: 1, sources: vec![cooldown], ..Default::default() };
    db.save_retry(key, &spent)?;
    assert!(db.reset_network_retry(key).is_err());
    let next = Generation { number: key.number + 1, ..key };
    // 模拟旧轮上次在新代预备凭据落盘之后、切换正文提交点之前崩溃。
    retry::advance(&db.dir(key.task)?, key, next)?;
    db.set_phase(key, Change { phase: Phase::Paused, intent: Some(Intent::NetworkPause), error: None })?;
    assert_eq!(db.reset_network_retry(key)?, 1);
    // 显式继续刚写完预算又被中断：重启绝不能把零消耗误当成 Run。
    let store = reopen_store(fx.root.path());
    let list = store.recover()?;
    let [paused] = list.as_slice() else { panic!("恢复记录必须只对应这份正文") };
    assert!(paused.network_paused);
    assert_eq!((paused.key, paused.phase), (key, Phase::Paused));
    assert_eq!(paused.retries.sources, [cooldown]);
    assert_eq!(paused.retries.used, 0);
    drop(list);
    assert_eq!(store.reset_network_retry(key)?, 1);
    store.set_phase(key, Change { phase: Phase::Queued, intent: Some(Intent::Run), error: None })?;
    let stage = Stage::allocate(&fx.target)?;
    assert_eq!(store.register_stage(key, &stage)?, next);
    assert_eq!(store.load_retry(next)?.first_source, 1);
    Ok(())
}
