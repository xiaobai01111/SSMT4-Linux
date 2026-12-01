//! 使用真实父日志和目录模拟掉电重开；
//! 控制回执必须先落盘，旧目录也不能借新路径继续写入。

use super::*;
use crate::server::{
    cache_management::{in_test_home, test_settlement_lease},
    download::object_identity,
    game_install::manifest::{Asset, Choice, Hash, Install, Plan},
};
use std::fs;

// 小型来源选择使用实际父目录身份，
// 不依赖测试进程自己的游戏库或 XDG 配置。
fn queued(dir: &File, id: i64) -> io::Result<Record> {
    Ok(Record {
        id,
        game_id: "fixture".into(),
        folder: "目录 @ 1".into(),
        revision: "a".repeat(64),
        selection: Choice { channel: String::new(), quality: String::new(), version: "1".into() },
        directory: object_identity(dir)?,
        phase: "queued".into(),
        plan_sha256: None,
        first_transfer: None,
        transfer_count: 0,
        snowflake_transfers: false,
        total: None,
        received: 0,
        attempt: None,
        error: None,
        settled: false,
    })
}

fn queued_slot(root: &Path, db: &Database) -> io::Result<Slot> {
    // 从真实编号分配器开始，测试重开使用与宿主相同的 nofollow 路径。
    let conn = db.read_connection().map_err(io::Error::other)?;
    let id = task_cache::allocate_after(root, 0, conn)?;
    let (_, dir) = task_cache::open_task(root, id)?;
    let record = queued(&dir, id)?;
    task_record::save(conn, (id, &dir), &record)?;
    Ok(Slot::new(dir, record))
}

fn queue(root: &Path) -> io::Result<(Service, i64)> {
    let db = Database::open_at(&root.join("library.sqlite3")).map_err(io::Error::other)?;
    let slot = queued_slot(root, &db)?;
    let id = slot.record.id;
    let mut state = State::new(db);
    state.active.insert(id, slot);
    let service = Service { root: root.into(), state: Mutex::new(state), wake: Condvar::new(), startup: Default::default() };
    Ok((service, id))
}

// 这些任务没有可继续的冻结成员；
// 一旦错误进入确认路径，控制调用必须让用例失败。
fn unexpected_ack() -> io::Result<()> {
    panic!("不应确认私有传输")
}

#[test]
fn parent_cache_signal_follows_durable_history_and_settled_record() -> io::Result<()> {
    in_test_home("server::game_install::service::tests::parent_cache_signal_follows_durable_history_and_settled_record", terminal_signal)
}

fn terminal_signal() -> io::Result<()> {
    let (signals, _host) = test_settlement_lease()?;
    let root = task_cache::root()?;
    let reader = database::for_user()?;
    let id = queued_slot(&root, &reader)?.record.id;
    let service = Service::for_user()?;
    let signal = signals.join("game_install");
    service.apply_control(id, Control::Pause, unexpected_ack)?;
    assert!(!signal.exists());
    // 未分配子任务的父取消直接结算。数据库和父日志都应已提交才可看到信号。
    service.apply_control(id, Control::Cancel, unexpected_ack)?;
    let (_, directory) = task_cache::open_task(&root, id)?;
    let db = reader.read_connection().map_err(io::Error::other)?;
    let durable: Record = task_record::load_from(db, id, &directory)?.ok_or_else(invalid)?;
    assert!(durable.settled && durable.phase == "cancelled");
    // 用宿主另一个读取连接检查历史，避免只验证写入者的内存视图。
    let state = service.lock()?;
    assert!(DownloadJob::recorded_game(db, id, &durable.game_id)?.is_some());
    assert!(signal.is_file());
    // 查询或重开已结父任务只读取原历史。
    fs::remove_file(&signal)?;
    assert!(Service::restore(&root, id, &state.receipts)?.is_none());
    assert!(!signal.exists());
    Ok(())
}

#[test]
fn startup_waits_for_the_original_publication_and_durable_history() -> io::Result<()> {
    in_test_home("server::game_install::service::tests::startup_waits_for_the_original_publication_and_durable_history", verify_startup)
}

fn publish_from_queue(root: &Path, db: &Database, mut slot: Slot) -> io::Result<Slot> {
    let r = &slot.record;
    let plan = Plan {
        game_id: r.game_id.clone(),
        folder: r.folder.clone(),
        revision: r.revision.clone(),
        required_launcher: None,
        prefix_launcher: None,
        channel: String::new(),
        quality: String::new(),
        version: "1".into(),
        entry: "game.exe".into(),
        assets: vec![Asset {
            path: "game.exe".into(),
            urls: vec!["https://example.test/game.exe".into()],
            size: 4,
            hash: Hash::Sha256("ab".repeat(32)),
        }],
        total_size: 4,
        target_sha256: "bc".repeat(32),
        install: Install::Files {},
    };
    let sha = plan.save(&slot.dir)?;
    // 游戏启动实际重开这个冻结计划与原发布阶段，网络不会参与门禁。
    slot.persist((root, db), |record| {
        record.plan_sha256 = Some(sha);
        (record.total, record.first_transfer, record.transfer_count) = (Some(4), Some(record.id + 1), 1);
        record.phase = "publishing".into();
    })?;
    Ok(slot)
}

fn verify_startup() -> io::Result<()> {
    let root = task_cache::root()?;
    let writer = database::for_user()?;
    let original = publish_from_queue(&root, &writer, queued_slot(&root, &writer)?)?;
    let mut paused = queued_slot(&root, &writer)?;
    paused.persist((&root, &writer), |record| {
        record.game_id = "paused".into();
        record.phase = "paused".into();
    })?;
    let service = Service::for_user()?;
    assert!(!service.cache_recovery_ready()?);
    // 活动任务锁被业务占用时，后台仍按暂时待就绪处理。
    {
        let _held = service.lock()?;
        assert!(!service.cache_recovery_ready()?);
    }
    // 原目录还在时，用同一父号写入另一份冻结计划摘要也不能伪造原发布结算。
    let mut swapped = (*original.record).clone();
    swapped.plan_sha256 = Some("ff".repeat(32));
    let db = writer.read_connection().map_err(io::Error::other)?;
    task_record::save(db, (swapped.id, &original.dir), &swapped)?;
    let error = service.cache_recovery_ready().expect_err("原冻结计划已变化");
    assert!(error.to_string().contains(&original.record.id.to_string()));
    task_record::save(db, (original.record.id, &original.dir), original.record.as_ref())?;
    // 两次就绪查询之间不再改动队列，用来检查门禁是否稳定。
    let mut state = service.lock()?;
    // 走真实持久结算及退出槽位流程。暂停兄弟在门禁通过后仍存在。
    service.end(&mut state, original.record.id, ("failed", Some("原发布核验失败".into())))?;
    assert!(state.active.contains_key(&paused.record.id));
    drop(state);
    assert!(service.cache_recovery_ready()?);
    // 重新查询同一批原任务时也应看到持久结算，无需暂停兄弟改变状态。
    assert!(service.cache_recovery_ready()?);
    Ok(())
}

#[test]
fn pause_reopens_from_disk_and_resolving_cannot_cross_barrier() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (queue, id) = queue(temp.path())?;
    assert!(queue.transition(id, ("queued", "resolving"))?);
    // 没有诊断修订表示普通用户控制，仍遵循原有暂停与恢复规则。
    queue.apply_control(id, Control::Pause, unexpected_ack)?;
    // 已经有一个旧解析者并不授权它写回新阶段，resume 也只恢复队列位置。
    assert!(!queue.transition(id, ("resolving", "downloading"))?);
    // 从磁盘重新加载，而非读取已经在内存里更新的暂停状态。
    let reopened = Service::restore(temp.path(), id, &queue.lock()?.receipts)?.ok_or_else(invalid)?;
    assert_eq!(reopened.record.phase, "paused");
    queue.apply_control(id, Control::Resume, unexpected_ack)?;
    assert_eq!(Service::restore(temp.path(), id, &queue.lock()?.receipts)?.ok_or_else(invalid)?.record.phase, "queued");
    Ok(())
}

#[test]
fn reused_task_directory_cannot_rebind_database_parent() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (queue, id) = queue(temp.path())?;
    let dir = temp.path().join(id.to_string());
    // 保持原 inode 打开，排除文件系统在替换时立即重复分配同一编号。
    let retained = crate::server::filesystem::open_existing(&dir)?;
    let moved = fs::rename(&dir, temp.path().join("original"));
    moved?;
    fs::create_dir(&dir)?;
    // 当前和重启后的执行者都不能借同一任务编号跨过 inode 边界。
    assert!(queue.apply_control(id, Control::Pause, unexpected_ack).is_err());
    let state = queue.lock()?;
    assert!(Service::restore(temp.path(), id, &state.receipts).is_err());
    // 新目录可通过普通数字枚举，但恢复不得因此认领原 SQLite 行。
    let db = state.receipts.read_connection().map_err(io::Error::other)?;
    // 原始证据仍在，换绑拒绝不能把父记录推进到 paused。
    let saved: Record = task_record::load_from(db, id, &retained)?.ok_or_else(invalid)?;
    assert_eq!(saved.phase, "queued");
    let (_, replacement) = task_cache::open_task(temp.path(), id)?;
    // 即使绕过服务队列直接访问仓库，也必须拒绝新缓冲目录。
    assert!(task_record::load_from::<Record>(db, id, &replacement).is_err());
    Ok(())
}

#[test]
fn installer_boundary_does_not_reopen() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (service, id) = queue(temp.path())?;
    let mut state = service.lock()?;
    let (slot, db) = state.editing(id)?;
    slot.persist((&service.root, db), |r| {
        r.plan_sha256 = Some("b".repeat(64));
        r.total = Some(0);
        r.transfer_count = 1;
        r.first_transfer = Some(id + 1);
        r.attempt = Some("c".repeat(32));
        r.phase = "running_installer".into();
    })?;
    drop(state);
    // 重复确认以及暂停/取消都不能把正在运行的尝试退回可执行的队列。
    for op in [Control::Pause, Control::Resume, Control::Cancel] {
        assert!(service.apply_control(id, op, unexpected_ack).is_err());
    }
    assert!(service.details(id).is_err());
    let entries = crate::server::task_progress::history(&service.lock()?.receipts, id)?;
    let value = serde_json::to_value(entries)?;
    assert_eq!(value[0]["phase"], "running_installer");
    Ok(())
}

#[test]
fn network_drain_receipt_cannot_replace_committed_cancel() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (service, id) = queue(temp.path())?;
    {
        let mut state = service.lock()?;
        let (slot, db) = state.editing(id)?;
        slot.persist((&service.root, db), |r| {
            r.plan_sha256 = Some("b".repeat(64));
            r.total = Some(8);
            r.transfer_count = 1;
            r.first_transfer = Some(id + 1);
            r.phase = "downloading".into();
        })?;
    }
    // 模拟工人携带已排空的网络暂停回执返回；
    // 用户取消已经先取得队列锁并同步到磁盘。
    service.apply_control(id, Control::Cancel, unexpected_ack)?;
    service.finish_pause(id, Some("连接超时，已暂停".into()), 4)?;
    let (_, dir) = task_cache::open_task(temp.path(), id)?;
    let state = service.lock()?;
    let db = state.receipts.read_connection().map_err(io::Error::other)?;
    let record: Record = task_record::load_from(db, id, &dir)?.ok_or_else(invalid)?;
    let stages = crate::server::task_progress::history(&state.receipts, id)?;
    assert_eq!(serde_json::to_value(stages)?[1]["phase"], "cancelling");
    assert_eq!(record.phase, "cancelling");
    assert!(record.error.is_none());
    Ok(())
}

#[test]
fn cleared_game_receipt_wins_before_parent_cache_is_retired() -> io::Result<()> {
    let temp = tempfile::tempdir()?;
    let (service, id) = queue(temp.path())?;
    {
        let mut state = service.lock()?;
        let (slot, db) = state.editing(id)?;
        slot.persist((&service.root, db), |r| r.phase = "cancelled".into())?;
        // 还原回执已提交并清除、但最后的父日志同步未完成的窗口，
        // 槽不能抢先覆盖数据库。
        state
            .receipts
            .write_transaction(|tx| {
                let inserted = tx.execute(
                    "INSERT INTO install_history(job_id,kind,release_id,phase,display_name)
                VALUES (?1,'game','fixture','cancelled','目录 @ 1')",
                    [id],
                )?;
                assert_eq!(inserted, 1);
                let deleted = tx.execute("DELETE FROM visible_install_history WHERE job_id=?1", [id])?;
                assert_eq!(deleted, 1);
                let changed = tx.execute("UPDATE download_history_state SET revision=1", [])?;
                assert_eq!(changed, 1);
                Ok(())
            })
            .map_err(io::Error::other)?;
    }
    assert!(service.page(None)?.is_empty());
    // 两种入口分别模拟轮询和重复控制：都须告知用户原终态，
    // 但不能把它重新加入历史。
    let query = service.active_job(id)?.ok_or_else(invalid)?;
    let repeated = service.apply_control(id, Control::Cancel, unexpected_ack)?.ok_or_else(invalid)?;
    for row in [query, repeated] {
        assert_eq!(row.phase, "cancelled");
        assert_eq!(serde_json::to_value(row)?["historyCleared"], true);
    }
    Ok(())
}
