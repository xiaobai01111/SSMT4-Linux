//! 只有活动远程任务有控制入口，重启后的发布以同一下载任务号的磁盘收据为准。

use super::{
    Store,
    remote_mod::{Recovery, Saved},
};
use crate::{
    UiIssue,
    server::{
        migoto::remote_mods,
        proton::jobs::{
            Control, DownloadJob,
            remote_mod::{frame, workspace_conflict},
        },
    },
};
use std::io;

impl Store {
    pub(in super::super) fn control_remote(&mut self, id: i64, command: Control) -> io::Result<Option<DownloadJob>> {
        let Some(mut job) = self.remote_job(id)? else { return Ok(None) };
        require_remote_control(command, &job.phase)?;
        // 重复取消只返回现有快照，不重复提交意图或覆盖最后一次字节采样。
        match command.transition(&job.phase, false)? {
            Some("cancelled") => return self.settle_remote(id, ("cancelled", None)).map(Some),
            Some("cancelling") => {
                self.mark_remote_cancelling(id)?;
                job.phase = "cancelling".into();
            }
            _ => (),
        }
        Ok(Some(job.snapshot(&self.remote)))
    }

    fn mark_remote_cancelling(&mut self, id: i64) -> io::Result<()> {
        // 先确保控制意图和最后采样落盘，传输回调随后观察内存停止位。
        let phase = frame("cancelling", self.remote.progress.as_ref().filter(|p| p.id == id));
        self.remote_phase(id, phase)?;
        if let Some(progress) = self.remote.progress.as_mut().filter(|p| p.id == id) {
            progress.cancelled = true;
        }
        Ok(())
    }

    pub(in super::super) fn recover_remote_mods(&mut self, interrupted: &str) -> io::Result<()> {
        // 授权不可重放，恢复只负责写终态，不重新下载或修改原游戏目录。
        while let Some(job) = self.recover_head()? {
            // 缺少原声明时，不能验证发布凭据或猜测替代目录。仍按原键保留历史和取消意图。
            let (id, terminal) = match job {
                Recovery::Known(job) => (job.id, recovered_phase(&job, interrupted)),
                Recovery::Removed { id, phase } if phase == "cancelling" => (id, ("cancelled", None)),
                Recovery::Removed { id, .. } => (id, ("failed", Some("原 Mod 工作区已不在资源声明中，无法确认安装结果。"))),
            };
            self.settle_remote(id, terminal)?;
        }
        Ok(())
    }
}

fn require_remote_control(command: Control, phase: &str) -> io::Result<()> {
    // 发布屏障沿用公共的“安装已开始”错误；其余阶段不承诺暂停续传。
    if command.supports_remote() || phase == "publishing" {
        return Ok(());
    }
    Err(io::Error::other(UiIssue::new("DOWNLOAD_INVALID_PHASE", "远程 Mod 下载不支持暂停或继续。")))
}

// 未进入发布屏障的任务无权认领磁盘上的任何旧版本。
fn recovered_phase<'a>(job: &Saved, interrupted: &'a str) -> (&'static str, Option<&'a str>) {
    match job.phase.as_str() {
        "cancelling" => ("cancelled", None),
        "publishing" => match remote_mods::published(job.request.provider_download(job.id, None)) {
            Ok(true) => ("complete", None),
            Ok(false) => ("failed", Some(interrupted)),
            // 无法核验发布凭据时不能宣称任务完成；保留可识别的工作区冲突。
            Err(error) => {
                crate::logging::business::recovery("remote_mod", Some(job.id), &error.to_string());
                ("failed", Some(workspace_conflict(&error).unwrap_or(interrupted)))
            }
        },
        _ => ("failed", Some(interrupted)),
    }
}
