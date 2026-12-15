//! 公共快照始终从当前阶段投影操作，历史不因旧任务标识重获权限。
use super::{DownloadJob, Subject};
use serde_json::{Value, json, to_value};

fn sample(subject: Subject) -> DownloadJob {
    DownloadJob::new((1, subject), "queued".into(), ("样本".into(), None))
}

#[test]
fn transfer_actions_follow_the_final_public_phase() -> serde_json::Result<()> {
    // 三类下载分别使用组件、资源包、启动器的真实业务标识分支。
    for subject in [Subject::Component("dxvk".into(), "id".into()), Subject::Migoto("id".into()), Subject::LauncherInstaller("id".into())] {
        let mut job = sample(subject);
        // 排队与下载都可暂停，只有已暂停的任务可继续。
        for (phase, expected) in
            [("queued", json!(["pause", "cancel"])), ("downloading", json!(["pause", "cancel"])), ("paused", json!(["resume", "cancel"]))]
        {
            job.phase = phase.into();
            assert_eq!(to_value(&job)?["actions"], expected);
        }
        // 同一对象可能先据父日志构造，再改为最终回执。
        for phase in ["pausing", "cancelling", "verifying", "extracting", "publishing", "complete", "failed", "cancelled", "unknown"] {
            job.phase = phase.into();
            assert_eq!(to_value(&job)?["actions"], json!([]), "{phase}");
        }
    }
    Ok(())
}

#[test]
fn games_offer_their_own_transition_and_confirmation_actions() -> serde_json::Result<()> {
    let mut game = DownloadJob::game(1, "fixture".into(), "游戏".into());
    // 解析和等待安装确认都只适用于游戏。运行向导后不再接受停止或重复授权。
    for (phase, actions) in [
        ("resolving", json!(["pause", "cancel"])),
        ("pausing", json!(["cancel"])),
        ("awaiting_installer", json!(["reviewInstaller", "cancel"])),
        ("running_installer", json!([])),
        ("complete", json!([])),
    ] {
        game.phase = phase.into();
        assert_eq!(to_value(&game)?["actions"], actions);
    }
    Ok(())
}

#[test]
fn incomplete_remote_history_remains_readable_without_a_target() -> serde_json::Result<()> {
    // 无工作区的旧历史、非规范代次、已损坏的附件都不能刷新当前安装。
    for release in [
        "game:52:nexus:4:3",
        "game:01:dx11:nexus:4:3",
        "game:52:wrong:nexus:4:3",
        "game:52:dx11:unknown/source:4:3",
        "game:52:dx11:constructor:4:3",
        "game:52:dx11:nexus:4:3:other",
        "game:52:dx11:nexus:4:0",
        "game:52:dx11:nexus:9007199254740992:3",
    ] {
        let mut row = sample(Subject::remote_history(release.into()));
        row.phase = "complete".into();
        // 拒绝定向刷新不应丢失任务本身或改写原来留存的标识。
        let view: Value = to_value(row)?;
        assert_eq!(view["releaseId"], release);
        assert_eq!(view["actions"], json!([]));
        assert!(view.as_object().is_some_and(|fields| !fields.contains_key("remoteMod")));
    }
    Ok(())
}

#[test]
fn historical_attachments_keep_retired_provider_identity() -> serde_json::Result<()> {
    // 展示已经持久化的身份不依赖活动资源，也不恢复任何执行权限或许可。
    let release = "game:52:dx11:former-source:4:3";
    let mut row = sample(Subject::remote_history(release.into()));
    row.phase = "complete".into();
    let view = to_value(row)?;
    assert_eq!(view["releaseId"], release);
    assert_eq!(view["actions"], json!([]));
    assert_eq!(view["remoteMod"], json!({"game":"game","task":"52","workspace":"dx11","provider":"former-source","item":4,"file":3}));
    Ok(())
}
