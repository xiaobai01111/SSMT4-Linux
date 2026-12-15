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
use serde_json::{json, to_value};
use std::{fs, io, path::Path};

fn fixture(item: i64) -> RemoteMod {
    RemoteMod {
        workspace: crate::server::migoto::local_mods::ModWorkspace::Dx11,
        game: "fixture-game".into(),
        // 高于 JS 安全整数上限的安装代次仍保持原编号。
        task: 9_007_199_254_740_993,
        provider: Provider::try_from("nexus".to_owned()).unwrap(),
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
    assert_eq!(store.next_remote()?.unwrap().id, id);
    assert_eq!(store.remote_page(Some(id))?[0].job_id, pending.job_id);
    let view = serde_json::to_value(queued)?;
    assert_eq!(view["kind"], "remoteMod");
    assert_eq!(view["releaseId"], "fixture-game:9007199254740993:dx11:nexus:40:21");
    // 原始任务号不得截断，且附件中不会出现名称或许可。
    assert_eq!(view["actions"], json!(["cancel"]));
    assert_eq!(
        view["remoteMod"],
        json!({"game":"fixture-game","task":"9007199254740993","workspace":"dx11","provider":"nexus","item":40,"file":21})
    );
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
    // 结算后从公共历史读出的附件与入队时相同，取消能力同时消失。
    let cancelled = to_value(&history[1])?;
    assert_eq!(cancelled["remoteMod"], view["remoteMod"]);
    assert_eq!(cancelled["actions"], json!([]));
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
    let hidden = resumed.public(done)?;
    assert!(hidden.history_cleared);
    // 已清除的终态仍可用于对账，不因可见性变化丢失目标。
    assert_eq!(to_value(hidden)?["remoteMod"], to_value(&history[0])?["remoteMod"]);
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

store_test!(remote_mod_duplicate_is_scoped_to_workspace, {
    let (mut store, _session) = protected_store()?;
    let first = store.enqueue_remote(fixture(40), None)?;
    let mut other = fixture(40);
    other.workspace = crate::server::migoto::local_mods::ModWorkspace::Dx12;
    let workspace = other.workspace;
    let second = store.enqueue_remote(other, None)?;
    assert_ne!(first.job_id, second.job_id);
    assert_eq!(store.remote_job(second.job_id)?.unwrap().request.workspace, workspace);
    store.settle_remote(second.job_id, ("complete", None))?;
    let (history, _) = store.history_page(None)?;
    let published = to_value(&history[0])?;
    assert_eq!(published["releaseId"], "fixture-game:9007199254740993:dx12:nexus:40:21");
    assert_eq!(published["remoteMod"]["workspace"], "dx12");
    assert_eq!(published["actions"], json!([]));
    Ok(())
});

store_test!(removed_workspace_never_claims_another_directory_or_blocks_following_jobs, {
    let (mut store, _session) = protected_store()?;
    let publishing = store.enqueue_remote(fixture(60), None)?.job_id;
    let cancelling = store.enqueue_remote(fixture(61), None)?.job_id;
    let registered = store.enqueue_remote(fixture(62), None)?.job_id;
    store.remote_phase(publishing, observed("publishing", 12))?;
    store.remote_phase(cancelling, observed("cancelling", 6))?;
    // 模拟新版声明不再提供的合法旧键。当前声明中的工作区及目录保持不变。
    store
        .db
        .write_transaction(|tx| {
            let changed = tx.execute("UPDATE remote_mod_jobs SET workspace='retired' WHERE job_id IN (?1,?2)", [publishing, cancelling])?;
            assert_eq!(changed, 2);
            Ok(())
        })
        .map_err(io::Error::other)?;
    drop(store);

    let mut resumed = super::Store::for_user()?;
    resumed.recover_remote_mods("测试中断")?;
    assert!(resumed.remote_page(None)?.is_empty());
    let (history, _) = resumed.history_page(None)?;
    // 未知工作区不能生成当前可点击的目标，也不能抹去原键、已有字节和用户取消意图。
    assert_eq!((history[0].job_id, history[0].error.as_deref()), (registered, Some("测试中断")));
    assert_eq!((history[1].job_id, history[1].phase.as_str(), history[1].received), (cancelling, "cancelled", 6));
    assert_eq!((history[2].job_id, history[2].phase.as_str(), history[2].received), (publishing, "failed", 12));
    let lost = to_value(&history[2])?;
    assert_eq!(lost["releaseId"], "fixture-game:9007199254740993:retired:nexus:60:21");
    assert!(lost["remoteMod"].is_null());
    Ok(())
});
