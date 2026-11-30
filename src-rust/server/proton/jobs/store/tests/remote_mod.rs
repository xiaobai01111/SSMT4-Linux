//! 远程任务跨进程只重开业务库；易失授权和速度不参与恢复。

use super::{in_store_home, protected_store};
use crate::server::{
    config::DATABASE_FILE,
    filesystem::UserDirs,
    migoto::remote_mods::Provider,
    // 和真实宿主共用提供方及任务快照，不用测试专用的远程任务类型。
    proton::jobs::{Control, RemoteMod, store::Progress},
    task_progress::Frame,
};
use std::{fs, io, path::Path};

fn fixture(item: i64) -> RemoteMod {
    RemoteMod {
        game: "fixture-game".into(),
        // 高于 JS 安全整数上限的安装代次仍保持原编号。
        task: 9_007_199_254_740_993,
        provider: Provider::Nexus,
        item,
        file: 21,
        name: "远程 Mod.zip".into(),
    }
}

store_test!(remote_mod_active_progress_cancel_and_history, {
    let (mut store, _session) = protected_store()?;
    let queued = store.enqueue_remote(fixture(40), Some("fixture-grant".into()))?;
    let duplicate = store.enqueue_remote(fixture(40), None)?;
    let pending = store.enqueue_remote(fixture(41), None)?;
    let id = queued.job_id;
    // 去重不抢占排队顺序；活动游标也不会返回已经跳过的父号。
    assert_eq!(duplicate.job_id, id);
    assert_eq!(store.next_remote(true)?.unwrap().id, id);
    assert_eq!(store.remote_page(Some(id))?[0].job_id, pending.job_id);
    let view = serde_json::to_value(queued)?;
    assert_eq!(view["kind"], "remoteMod");
    assert_eq!(view["releaseId"], "fixture-game:9007199254740993:nexus:40:21");
    assert_eq!(view["name"], "远程 Mod.zip");
    let secret = view.get("grant");
    assert!(secret.is_none());
    // 暂停不会修改等待顺位；尚未领取的另一队项可以直接结算取消。
    assert_control_error(&mut store, (id, Control::Pause), "DOWNLOAD_INVALID_PHASE");
    assert_eq!(store.control_remote(pending.job_id, Control::Cancel)?.unwrap().phase, "cancelled");

    // 传输现场尚未排空，用户取消只提交意图，并持久化最后一份采样。
    store.remote_phase(id, Frame { phase: "downloading", ..Frame::default() })?;
    let mut progress = Progress::new(id);
    progress.update(8, Some(12));
    store.remote.progress = Some(progress);
    assert_eq!(store.remote_page(None)?[0].received, 8);
    assert_eq!(store.control_remote(id, Control::Cancel)?.unwrap().phase, "cancelling");
    assert!(store.remote.progress.as_ref().unwrap().cancelled);
    assert_eq!(store.control_remote(id, Control::Cancel)?.unwrap().phase, "cancelling");

    // 相当于取消后、工人排空前强杀宿主；重启时不再有写入者。
    drop(store);
    let mut store = super::Store::for_user()?;
    // 新宿主只看到持久取消意图，不能从授权缓存重发下载。
    assert!(store.remote.grants.is_empty());
    store.recover_remote_mods("测试中断")?;
    assert!(store.remote_page(None)?.is_empty());
    let (history, _) = store.history_page(None)?;
    assert_eq!((history[1].job_id, history[1].phase.as_str(), history[1].received), (id, "cancelled", 8));
    assert_eq!(history[1].total, Some(12));
    // 授权不能出现在主库，也不能写进尚未并入主库的事务日志。
    assert_grant_not_persisted(&UserDirs::current()?.config_dir())
});

fn assert_grant_not_persisted(base: &Path) -> io::Result<()> {
    for suffix in ["", "-wal", "-journal"] {
        let path = base.join(format!("{DATABASE_FILE}{suffix}"));
        if suffix.is_empty() || path.try_exists()? {
            let bytes = fs::read(&path)?;
            assert!(!bytes.windows(b"fixture-grant".len()).any(|part| part == b"fixture-grant"), "{}", path.display());
        }
    }
    Ok(())
}

store_test!(remote_mod_restart_settles_interrupted_work_and_keeps_published_history, {
    let (mut host, _session) = protected_store()?;
    let running = host.enqueue_remote(fixture(50), None)?.job_id;
    host.remote_phase(running, observed("downloading", 5))?;
    let queued = host.enqueue_remote(fixture(51), None)?.job_id;
    let done = host.enqueue_remote(fixture(52), None)?.job_id;
    host.remote_phase(done, observed("publishing", 12))?;
    assert_control_error(&mut host, (done, Control::Cancel), "DOWNLOAD_INSTALL_STARTED");
    host.settle_remote(done, ("complete", None))?;
    // 新宿主只从磁盘恢复，不借用上轮内存。
    drop(host);

    let mut resumed = super::Store::for_user()?;
    resumed.recover_remote_mods("测试中断")?;
    assert!(resumed.remote_page(None)?.is_empty());
    let (history, _) = resumed.history_page(None)?;
    assert_eq!((history[0].job_id, history[0].phase.as_str(), history[0].received), (done, "complete", 12));
    assert_eq!((history[1].job_id, history[1].phase.as_str()), (queued, "failed"));
    assert_eq!((history[2].job_id, history[2].phase.as_str(), history[2].received), (running, "failed", 5));
    assert_eq!(history[2].error.as_deref(), Some("测试中断"));
    // 清空可见历史不破坏回执，也不会使任务再次变成可领取状态。
    resumed.clear_history()?;
    assert!(resumed.history_page(None)?.0.is_empty());
    assert!(resumed.public(done)?.history_cleared);
    Ok(())
});

// 两种拒绝分别验证稳定协议错误，避免任意数据库故障让测试通过。
fn assert_control_error(store: &mut super::Store, (id, command): (i64, Control), code: &str) {
    let error = store.control_remote(id, command).err().expect("应拒绝远程 Mod 控制");
    assert_eq!(crate::UiIssue::from_io(&error).map(|issue| issue.code), Some(code));
}

fn observed(phase: &str, received: u64) -> Frame<'_> {
    Frame { phase, received: Some(received), total: Some(12), ..Frame::default() }
}
