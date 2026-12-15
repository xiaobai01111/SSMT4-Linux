//! 远程 Mod 有独立执行槽；授权随宿主停止失效，原子发布由安装器提供收据。

use super::{Center, DownloadJob, Store, bounded, store::Progress};
use crate::server::{
    game_install::manifest::valid_id,
    migoto::remote_mods::{self, Download, Provider},
    task_progress::Frame,
};
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
};

pub(in super::super) struct RemoteMod {
    pub game: String,
    pub task: i64,
    pub workspace: crate::server::migoto::local_mods::ModWorkspace,
    pub provider: Provider,
    pub item: i64,
    pub file: i64,
    pub name: String,
}

impl RemoteMod {
    // 与 SQLite 历史的组装顺序一致，不使用可变的显示名称作为身份。
    pub(in super::super) fn release_id(&self) -> String {
        format!("{}:{}:{}:{}:{}:{}", self.game, self.task, self.workspace.key(), self.provider.id(), self.item, self.file)
    }

    pub(in super::super) fn valid(&self) -> bool {
        valid_id(&self.game) && self.task > 0 && [self.item, self.file].into_iter().all(valid_attachment) && valid_name(&self.name)
    }

    // DB CHECK 保证编号为正，协议限制上界；转换只发生在提供方接口。
    pub(super) fn provider_download<'a>(&'a self, job_id: i64, grant: Option<&'a str>) -> Download<'a> {
        Download {
            job_id,
            game: &self.game,
            task: self.task,
            workspace: self.workspace,
            provider: &self.provider,
            item: self.item as u64,
            file: self.file as u64,
            grant,
        }
    }
}

// 站点编号在 JS 以 number 传输；更大的数字可能已被静默舍入。
pub(super) fn valid_attachment(id: i64) -> bool {
    (1..=(1_i64 << 53) - 1).contains(&id)
}

// 文本进入公共通知与阶段记录，所以按 UTF-8 字节限制单条回执。
fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 512 && !name.chars().any(char::is_control)
}

const CLOSED: &str = "下载中心已关闭，请重新提交此 Mod 下载。";
pub(super) const INTERRUPTED: &str = "上次 Mod 下载未完成，请重新提交。";

impl Center<'_> {
    pub(in super::super) fn enqueue_remote_mod(&self, request: RemoteMod, grant: Option<String>) -> io::Result<DownloadJob> {
        if !request.valid() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "远程 Mod 标识或名称无效。"));
        }
        remote_mods::authorize_download((&request.game, &request.provider), (request.item as u64, request.file as u64), grant.as_deref())?;
        // 接单检查和授权入队共用账本锁，关闭不会在二者之间抢占。
        let mut store = self.ledger()?;
        self.accepting()?;
        if store.remote.unavailable {
            return Err(io::Error::other("远程 Mod 下载执行器不可用。"));
        }
        let job = store.enqueue_remote(request, grant)?;
        self.wake.notify_all();
        Ok(job)
    }

    pub(super) fn run_remote_mods(&self) -> io::Result<()> {
        let outcome = self.drain_remote_mods();
        let mut store = self.ledger()?;
        store.remote.unavailable = true;
        // 执行器异常退出也拒收新任务，持久化未完成状态供历史查询。
        store.recover_remote_mods(if outcome.is_ok() { CLOSED } else { INTERRUPTED })?;
        outcome
    }

    fn drain_remote_mods(&self) -> io::Result<()> {
        let mut store = self.ledger()?;
        // 空队列在同一把条件锁下休眠，避免丢失首次入队或退出的唤醒。
        while !self.stopping() {
            let Some(job) = store.next_remote()? else {
                store = self.wake.wait(store).map_err(|_| io::Error::other("下载账本锁异常"))?;
                continue;
            };
            // 公开阶段落盘后再交出授权；队列取消可以立即释放未使用的授权。
            let id = job.id;
            store.remote_phase(id, frame("downloading", None))?;
            store.remote.progress = Some(Progress::new(id));
            let grant = store.remote.grants.remove(&id);
            drop(store);
            let outcome = self.download_remote(job.request, id, grant);
            store = self.ledger()?;
            self.finish_remote(&mut store, id, outcome)?;
        }
        Ok(())
    }

    fn download_remote(&self, request: RemoteMod, id: i64, grant: Option<String>) -> io::Result<()> {
        // 单个安装器 panic 不应杀掉队列，也不把 panic 内容写入任务回执。
        // 授权随本次调用释放，不会留到历史提交。
        catch_unwind(AssertUnwindSafe(|| {
            remote_mods::download(
                request.provider_download(id, grant.as_deref()),
                |received, total| self.remote_sample(id, received, total),
                || self.begin_remote_install(id),
            )
        }))
        .unwrap_or_else(|_| Err(io::Error::other("远程 Mod 安装器异常退出。")))
    }

    // 传输按实写字节回调；只在账本锁内检查控制意图和刷新计量。
    fn remote_sample(&self, id: i64, received: u64, total: Option<u64>) -> io::Result<()> {
        let mut store = self.ledger()?;
        let progress = self.remote_transfer(&mut store, id)?;
        if received > i64::MAX as u64 || total.is_some_and(|bytes| bytes > i64::MAX as u64) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "Mod 附件超过受支持的大小。"));
        }
        // 查询始终读到最新字节；每秒只写一次样本，避免传输小块触发大量事务。
        if progress.update(received, total) {
            let sample = frame("downloading", Some(progress));
            store.sample(id, sample, true)?;
        }
        Ok(())
    }

    // 取消意图和关闭信号同样拦住最后一次发布交接。
    fn remote_transfer<'s>(&self, store: &'s mut Store, id: i64) -> io::Result<&'s mut Progress> {
        store
            .remote
            .progress
            .as_mut()
            .filter(|p| p.id == id && !p.cancelled && !self.stopping())
            .ok_or_else(|| io::Error::new(io::ErrorKind::Interrupted, "远程 Mod 下载已中断。"))
    }

    fn begin_remote_install(&self, id: i64) -> io::Result<()> {
        let mut store = self.ledger()?;
        let progress = self.remote_transfer(&mut store, id)?;
        // 未知长度的下载直到完整写入才有确切总量；交接落盘后不可再接收取消。
        progress.total = Some(progress.received);
        let phase = frame("publishing", Some(progress));
        store.remote_phase(id, phase)
    }

    // 网络操作结束后按账本状态结算，不能根据领取时的旧快照判断取消。
    fn finish_remote(&self, store: &mut Store, id: i64, result: io::Result<()>) -> io::Result<()> {
        let job = store.remote_job(id)?.ok_or_else(|| io::Error::other("远程 Mod 任务状态已变化。"))?;
        if job.phase == "cancelling" {
            return store.settle_remote(id, ("cancelled", None)).map(drop);
        }
        let failure = match result {
            Ok(()) if job.phase == "publishing" => return store.settle_remote(id, ("complete", None)).map(drop),
            Ok(()) => "远程 Mod 安装器未确认发布。".into(),
            Err(error) => remote_failure(error, self.stopping(), &job.phase),
        };
        // 最后一个采样周期内的已写字节也应进入失败历史。
        let sample = frame(&job.phase, store.remote.progress.as_ref());
        store.sample(id, sample, true)?;
        store.settle_remote(id, ("failed", Some(bounded(&failure)))).map(drop)
    }
}

pub(super) fn workspace_conflict(error: &io::Error) -> Option<&'static str> {
    crate::UiIssue::from_io(error).map(|issue| issue.code).filter(|code| *code == crate::server::migoto::local_mods::BODY_CONFLICT)
}

fn remote_failure(error: io::Error, stopping: bool, phase: &str) -> String {
    if stopping && phase == "downloading" && error.kind() == io::ErrorKind::Interrupted {
        return CLOSED.into();
    }
    workspace_conflict(&error).map_or_else(|| error.to_string(), str::to_owned)
}

// 阶段和计量沿用公共历史格式，不另存一份远程 Mod 进度记录。
pub(super) fn frame<'a>(phase: &'a str, progress: Option<&Progress>) -> Frame<'a> {
    Frame { phase, received: progress.map(|p| p.received), total: progress.and_then(|p| p.total), ..Frame::default() }
}
