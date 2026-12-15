//! 使用真实任务目录、原子日志与独立数据库连接模拟终态交接前后掉电。

use super::{Kind, Store};
use crate::server::{
    cache_management::{in_test_home, test_settlement_lease},
    filesystem::storage_base,
    metadata::Session,
    task_cache,
};
use std::{fs, io};

macro_rules! store_test {
    ($name:ident, $body:block) => {
        #[test]
        fn $name() -> io::Result<()> {
            let name = concat!(module_path!(), "::", stringify!($name));
            in_store_home(name.trim_start_matches("ssmt4_linux::"), || $body)?;
            Ok(())
        }
    };
}

mod remote_mod;

fn in_store_home(name: &str, run: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    in_test_home(name, || {
        // 元数据不会跟随自定义 SQLite 路径；业务库与可信头都必须留在子进程的临时根。
        assert_eq!(storage_base()?, std::env::current_dir()?);
        run()?;
        Ok(())
    })?;
    Ok(())
}

fn protected_store() -> io::Result<(Store, Session)> {
    // 先建立实际业务库，正常启动才能把空历史和初始清空世代纳入可信基线。
    let store = Store::for_user()?;
    let mut session = Session::start()?;
    assert!(!session.recovery(), "{}", session.reason());
    session.initialized(true)?;
    Ok((store, session))
}

// 元数据超时重试已真正结束，以下用例只检验携带该回执的账本提交与重启。
const METADATA_TIMEOUT: &str = "版本信息：连接超时（已重试 1 次），已暂停";

fn downloading_fixture(host: &mut Store, kind: Kind, release: &str) -> io::Result<i64> {
    // 组件测试统一经过父队列状态迁移，不直接伪造正在传输的日志。
    let id = host.enqueue(kind, release)?;
    host.phase(id, "downloading")?;
    Ok(id)
}

store_test!(settles_pending_tasks_from_the_previous_version, {
    let (mut host, _session) = protected_store()?;
    let previous = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.ready")?;
    host.fail(previous, "下载中断")?;
    let child = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.ready")?;
    let (_, directory) = task_cache::open_task(&host.root, child)?;
    let name = "job.json".as_ref();
    // 写出旧版已经接单的日志，普通新任务没有关联字段。
    let mut record: serde_json::Value = task_cache::load(&directory, name)?.ok_or_else(|| io::Error::other("缺少任务日志"))?;
    let source = record.get("retry_of");
    assert!(source.is_none());
    record["retry_of"] = previous.into();
    task_cache::save(&directory, name, &record)?;
    // 释放本轮连接，令普通宿主从磁盘恢复旧格式任务。
    drop(host);
    let mut restored = Store::for_user()?;
    restored.phase(child, "cancelled")?;
    assert_eq!(restored.public(previous)?.phase, "failed");
    assert_eq!(restored.public(child)?.phase, "cancelled");
    // 终态和旧父号的关系应在同一事务内提交。
    let origin: i64 = restored
        .connection()?
        .query_row("SELECT failed_job FROM component_job_retries WHERE retry_job=?1", [child], crate::server::database::first_column)
        .map_err(io::Error::other)?;
    assert_eq!(origin, previous);
    Ok(())
});

store_test!(component_samples_still_update_the_current_sqlite_stage, {
    use crate::server::task_progress::{self, Frame};
    let (mut host, _session) = protected_store()?;
    let id = downloading_fixture(&mut host, Kind::resolve("proton").expect("测试组件声明"), "proton.progress")?;
    let reader = Store::for_user()?;
    // 共享采样入口仍在原阶段内更新，另一个连接可以即时读回；游戏文件不能取代组件采样。
    for received in [3, 7] {
        host.sample(id, Frame { phase: "downloading", received: Some(received), total: Some(9), ..Frame::default() }, true)?;
        let stages = task_progress::history(&reader.db, id)?;
        assert_eq!(stages.iter().filter(|s| s.phase == "downloading").count(), 1);
        assert_eq!(stages.last().unwrap().received, Some(received as i64));
    }
    host.phase(id, "cancelled")?;
    // 迟到的样本仍不能覆盖已提交的组件回执。
    host.sample(id, Frame { phase: "downloading", received: Some(9), ..Frame::default() }, true)?;
    let stages = task_progress::history(&reader.db, id)?;
    let last = stages.last().unwrap();
    assert_eq!((last.phase.as_str(), last.received), ("cancelled", Some(7)));
    Ok(())
});

store_test!(component_cache_signal_follows_committed_terminal_history, {
    let (signals, _host) = test_settlement_lease()?;
    let signal = signals.join("proton");
    let (mut host, _session) = protected_store()?;
    let id = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.settlement")?;
    host.phase(id, "downloading")?;
    host.pause_network(id, METADATA_TIMEOUT.into())?;
    assert!(!signal.exists());
    // 市场版本未冻结也可以先取消。只有 SQLite 终态持久后才触发缓存检查。
    host.phase(id, "cancelled")?;
    assert_eq!(Store::for_user()?.public(id)?.phase, "cancelled");
    assert!(signal.is_file());
    fs::remove_file(&signal)?;
    // 重开后轮询旧结算不发送新的信号。
    assert_eq!(host.public(id)?.phase, "cancelled");
    assert!(!signal.exists());
    Ok(())
});

store_test!(offline_metadata_remains_active_but_unclaimed_after_restart, {
    let (mut host, _session) = protected_store()?;
    let id = downloading_fixture(&mut host, Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.1.2")?;
    // 尚未冻结链接，故没有可依赖的原生子任务；暂停意图必须在业务账本内自足。
    host.pause_network(id, METADATA_TIMEOUT.into())?;
    drop(host);
    let mut restored = Store::for_user()?;
    let next = restored.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.2.3")?;
    assert_eq!(restored.next(Kind::resolve("dxvk").expect("测试组件声明"))?.unwrap().id, next);
    assert!(restored.history_page(None)?.0.is_empty());
    let paused = restored.public(id)?;
    assert_eq!(paused.phase, "paused");
    assert_eq!(paused.error.as_deref(), Some(METADATA_TIMEOUT));
    // 显式继续重新使用原编号并清除诊断，不会认领另一项或留下假的历史失败。
    restored.phase(id, "queued")?;
    assert!(restored.public(id)?.error.is_none());
    assert_eq!(restored.next(Kind::resolve("dxvk").expect("测试组件声明"))?.unwrap().id, id);
    Ok(())
});

store_test!(stale_metadata_fault_cannot_replace_a_control_intent, {
    let (mut host, _session) = protected_store()?;
    let id = downloading_fixture(&mut host, Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.1.2")?;
    host.phase(id, "pausing")?;
    assert!(host.pause_network(id, METADATA_TIMEOUT.into()).is_err());
    host.phase(id, "paused")?;
    // 手动暂停不显示网络原因；从暂停取消仍写入原有的取消历史。
    assert!(host.public(id)?.error.is_none());
    host.phase(id, "cancelled")?;
    assert_eq!(host.public(id)?.phase, "cancelled");
    Ok(())
});

store_test!(terminal_intent_survives_a_failed_history_commit, {
    let (mut host, _session) = protected_store()?;
    let id = downloading_fixture(&mut host, Kind::resolve("proton").expect("测试组件声明"), "proton.failure")?;
    let dir = task_cache::task_dir(&host.root, id)?;
    let personal = dir.join("personal");
    let write = fs::write(&personal, b"not owned");
    write.map_err(|e| io::Error::new(e.kind(), format!("放置非任务文件：{e}")))?;
    // 触发器精确阻断第二步历史提交，不阻断第一步文件落盘。
    let trigger = "CREATE TRIGGER reject_history BEFORE INSERT ON install_history BEGIN SELECT RAISE(ABORT, 'interrupted'); END";
    host.connection()?.execute_batch(trigger).map_err(io::Error::other)?;
    let interrupted = host.fail(id, "停止原因").expect_err("故障触发器应拒绝历史提交");
    assert!(interrupted.to_string().contains("interrupted"), "{interrupted}");
    let terminal_log = fs::read(dir.join("job.json"))?;
    drop(host);

    let mut recovered = Store::for_user()?;
    recovered.connection()?.execute_batch("DROP TRIGGER reject_history").map_err(io::Error::other)?;
    // 不显式结算，领单过程应自行重放日志，而不是把失败任务派给 worker。
    assert!(recovered.next(Kind::resolve("proton").expect("测试组件声明"))?.is_none());
    assert!(recovered.active_page(None)?.is_empty());
    let (history, _) = recovered.history_page(None)?;
    assert_eq!(history.len(), 1);
    assert_eq!(history[0].error.as_deref(), Some("停止原因"));
    assert_eq!(recovered.public(id)?.phase, "failed");
    let retained = fs::read(personal)?;
    assert_eq!(retained, b"not owned");
    assert!(!dir.join("job.json").try_exists()?);
    // 清空后再恢复未解绑的旧日志；永久回执仍阻止二次派工或重新加回列表。
    recovered.clear_history()?;
    let restore = fs::write(dir.join("job.json"), terminal_log);
    restore.map_err(|e| io::Error::new(e.kind(), format!("还原未解绑的日志：{e}")))?;
    drop(recovered);
    let mut replay = Store::for_user()?;
    assert!(replay.next(Kind::resolve("proton").expect("测试组件声明"))?.is_none());
    let (visible, revision) = replay.history_page(None)?;
    assert!(visible.is_empty());
    assert_eq!(revision, 1);
    assert_eq!(serde_json::to_value(replay.public(id)?)?["historyCleared"], true);
    assert!(!dir.join("job.json").try_exists()?);
    Ok(())
});

store_test!(clearing_task_cache_does_not_reuse_terminal_ids, {
    let (mut host, _session) = protected_store()?;
    let first = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.ready")?;
    assert_eq!(host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.ready")?, first);
    host.phase(first, "cancelled")?;
    host.clear_history()?;
    // 连分配器高水位一并丢失，此时防止编号重用只能依靠业务库记录。
    fs::remove_dir_all(&host.root)?;
    drop(host);
    let mut host = Store::for_user()?;
    let next = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.ready")?;
    assert!(next > first);
    assert_eq!(host.public(first)?.phase, "cancelled");
    assert_eq!(host.active_page(None)?.first().map(|j| j.job_id), Some(next));
    Ok(())
});

store_test!(history_interleaves_games_and_components_with_one_numeric_cursor, {
    // 只测分页投影；批量 SQL 夹具不作为受保护的业务结算。
    let mut store = Store::for_user()?;
    // 编号跨过 JS 安全整数上限且两种类别交错；
    // 先按类别截断会漏行，浮点编号会串行。
    const BASE: i64 = 9_007_199_254_740_992;
    let sql = "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n<56)
        INSERT INTO install_history(job_id,kind,release_id,phase,display_name)
        SELECT ?1+n, CASE n%2 WHEN 0 THEN 'game' ELSE 'dxvk' END, 'fixture','cancelled','name' FROM ids";
    let conn = store.connection()?;
    let count = conn.execute(sql, [BASE]).map_err(io::Error::other)?;
    assert_eq!(count, 56);
    let (page, generation) = store.history_page(None)?;
    let (next, next_generation) = store.history_page(Some(page[49].job_id))?;
    assert_eq!((generation, next_generation), (0, 0));
    // Store 的第 51 行只供 Center 决定是否返回 nextCursor，不属于首屏。
    let items = page[..50].iter().chain(next.iter());
    // 分页后必须仍能用正确的业务键查询，且不把另一类任务的键发给前端。
    for (job, n) in items.zip((1..=56).rev()) {
        let value = serde_json::to_value(job)?;
        assert_eq!(value["jobId"], (BASE + n).to_string());
        assert_eq!(value[if n % 2 == 0 { "gameId" } else { "releaseId" }], "fixture");
        let fields = value.as_object().expect("宿主应序列化任务对象");
        assert!(!fields.contains_key("historyCleared"));
        assert!(!fields.contains_key(if n % 2 == 0 { "releaseId" } else { "gameId" }));
    }
    assert_eq!((page.len(), next.len()), (51, 6));
    Ok(())
});

store_test!(settlement_order_not_job_id_controls_visibility, {
    let (mut host, _session) = protected_store()?;
    // 两个类别的任务先后分配；旧编号保持暂停，让新编号先失去执行资格。
    let late = host.enqueue(Kind::resolve("proton").expect("测试组件声明"), "proton.late")?;
    host.phase(late, "paused")?;
    let early = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.early")?;
    host.fail(early, "传输终止")?;
    assert!(late < early);
    host.clear_history()?;
    host.clear_history()?;
    // 另一个连接仍能取得原失败原因，但旧游标或重放不能越过新的清空世代。
    let mut observer = Store::for_user()?;
    let (empty, generation) = observer.history_page(Some(early))?;
    assert!(empty.is_empty());
    assert_eq!(generation, 2);
    let hidden = observer.public(early)?;
    assert!(hidden.history_cleared);
    assert_eq!(hidden.error.as_deref(), Some("传输终止"));
    // 清空与查询都没有代替用户取消；直到原活动任务真的结束，它才进入新世代。
    assert_eq!(observer.public(late)?.phase, "paused");
    host.phase(late, "cancelled")?;
    let (visible, same_generation) = observer.history_page(None)?;
    assert_eq!(same_generation, generation);
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].job_id, late);
    assert!(!visible[0].history_cleared);
    Ok(())
});

store_test!(failed_revision_update_rolls_back_removed_rows, {
    let (mut host, _session) = protected_store()?;
    let id = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.rollback")?;
    host.phase(id, "cancelled")?;
    // 在可见索引已删除、但事务还未提交的时刻制造第二步故障。
    host.connection()?
        .execute_batch(
            "CREATE TRIGGER block_revision BEFORE UPDATE ON download_history_state
        BEGIN SELECT RAISE(ABORT, 'interrupted'); END",
        )
        .map_err(io::Error::other)?;
    let fault = host.clear_history().expect_err("更新世代遇到注入故障应回滚");
    assert!(fault.to_string().contains("interrupted"), "{fault}");
    // 独立连接同时检查旧页、旧世代和可查询的回执，排除只在内存里撤销的假象。
    let mut reopened = Store::for_user()?;
    let (unchanged, revision) = reopened.history_page(None)?;
    assert_eq!((unchanged.len(), revision), (1, 0));
    assert_eq!(unchanged[0].job_id, id);
    let receipt = reopened.public(id)?;
    assert_eq!(receipt.phase, "cancelled");
    assert!(!receipt.history_cleared);
    Ok(())
});

store_test!(clear_history_rejects_untrusted_revision, {
    let (mut host, _session) = protected_store()?;
    let id = host.enqueue(Kind::resolve("dxvk").expect("测试组件声明"), "dxvk.untrusted")?;
    host.phase(id, "cancelled")?;
    // 另一连接不是正式清空写者，不能让活动宿主认可其直接修改的世代。
    let mut outside = Store::for_user()?;
    outside.connection()?.execute_batch("UPDATE download_history_state SET revision=revision+1").map_err(io::Error::other)?;
    let error = host.clear_history().expect_err("必须拒绝未受保护的前态");
    assert!(error.to_string().contains("源前态与可信版本不符"), "{error}");
    let (rows, revision) = host.history_page(None)?;
    assert_eq!((rows.len(), revision), (1, 1));
    assert_eq!(rows[0].job_id, id);
    assert!(!host.public(id)?.history_cleared);
    Ok(())
});

store_test!(history_page_keeps_one_snapshot_during_concurrent_clear, {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    let (mut reader, _session) = protected_store()?;
    // WAL 允许读快照存活时另一连接完成提交；默认回滚日志下写者会等待读者。
    reader.connection()?.execute_batch("PRAGMA journal_mode=WAL").map_err(io::Error::other)?;
    let id = reader.enqueue(Kind::resolve("vkd3d").expect("测试组件声明"), "vkd3d.snapshot")?;
    reader.phase(id, "cancelled")?;
    let mut writer = Some(Store::for_user()?);
    let (report, completed) = std::sync::mpsc::channel();
    // 在分页 SQL 准备时精确插入另一个连接的提交，
    // 不用睡眠猜测读事务的进度。
    reader
        .connection()?
        .authorizer(Some(move |ctx: AuthContext<'_>| {
            let loading = matches!(ctx.action, AuthAction::Read { table_name: "visible_install_history", .. });
            if loading && let Some(mut other) = writer.take() {
                let (authorization, result) = match other.clear_history() {
                    Ok(()) => (Authorization::Allow, Ok(())),
                    Err(error) => (Authorization::Deny, Err(error)),
                };
                let delivered = report.send(result);
                delivered.expect("接收端仍在等待写侧结果");
                return authorization;
            }
            Authorization::Allow
        }))
        .map_err(io::Error::other)?;
    let (before, old_revision) = reader.history_page(None).map_err(|read_error| {
        // 授权器拒绝时优先报告真正的写侧错误，而不是 SQLite 的通用授权错误。
        match completed.try_recv() {
            Ok(Err(write_error)) => write_error,
            _ => read_error,
        }
    })?;
    reader.connection()?.authorizer(None::<fn(AuthContext<'_>) -> Authorization>).map_err(io::Error::other)?;
    // 未触发钩子也不能算作通过。
    completed.try_recv().expect("分页必须读取可见索引")?;
    assert_eq!((before.len(), old_revision), (1, 0));
    assert_eq!(before[0].job_id, id);
    // 第二次首屏查询重新开启读事务，不应继续沿用上一个快照中的可见行。
    let (after, new_revision) = reader.history_page(None)?;
    assert!(after.is_empty());
    assert_eq!(new_revision, 1);
    Ok(())
});

store_test!(one_visible_row_does_not_scan_thousands_of_hidden_receipts, {
    // 只测业务库查询的指令量，不需要为批量 SQL 夹具建立档案。
    let mut host = Store::for_user()?;
    // 全部高编号都是合法而不可见的回执；
    // 不得靠损坏数据或缺页让查询提前失败。
    let seed = "WITH RECURSIVE ids(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM ids WHERE n<8192)
        INSERT INTO install_history(job_id,kind,release_id,phase,display_name)
        SELECT n,'game','fixture','failed','name' FROM ids";
    host.connection()?.execute_batch(seed).map_err(io::Error::other)?;
    host.clear_history()?;
    host.connection()?
        .execute_batch("INSERT INTO install_history VALUES(1,'dxvk','late','complete','name',0,NULL)")
        .map_err(io::Error::other)?;
    // 虚拟机指令限额不依赖机器速度；
    // 倒序扫描整个永久回执表才能找到旧号的实现将被打断。
    host.connection()?.progress_handler(4096, Some(|| true)).map_err(io::Error::other)?;
    let (rows, revision) = host.history_page(None)?;
    assert_eq!((rows.len(), revision), (1, 1));
    assert_eq!(rows[0].job_id, 1);
    Ok(())
});
