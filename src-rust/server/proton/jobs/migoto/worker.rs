//! 子附件串行占用文件槽，父任务保持同一编号；只在缓存发布后写成功历史。

use super::{Center, Frozen, MemberPlan, Phase, Store, UserDirs, active, packages, scan, task_cache};
use crate::server::download::DownloadError;
use std::{fs::File, io, sync::MutexGuard, time::Duration};
// 下载器独立推进网络；父工人只采样、接管阶段和响应控制唤醒。

const POLL: Duration = Duration::from_millis(150);

impl Center<'_> {
    pub(in super::super) fn run_migoto(&self) -> io::Result<()> {
        // 恢复先清理已结算工作区，再接管中断的父任务。
        self.replay_migoto_retirement()?;
        let mut store = self.ledger()?;
        while !self.stopping() {
            // 空队列休眠时持同一个条件锁，避免错过刚提交的请求。
            let Some(job) = next(&mut store)? else {
                store = self.wake.wait(store).map_err(|_| io::Error::other("下载账本锁异常"))?;
                continue;
            };
            let id = job.id();
            // 解析附件、核对摘要及解包都不能长期占用界面查询锁。
            drop(store);
            let step = self.advance_migoto(job);
            store = self.ledger()?;
            if !self.step_migoto(&mut store, id, step)? {
                store = self.wait_migoto(store)?;
            }
        }
        Ok(())
    }

    // 短轮询用于采样底层进度；父控制仍通过条件变量实时唤醒。
    fn wait_migoto<'a>(&self, store: MutexGuard<'a, Store>) -> io::Result<MutexGuard<'a, Store>> {
        let (store, _) = self.wake.wait_timeout(store, POLL).map_err(|_| io::Error::other("下载账本锁异常"))?;
        Ok(store)
    }

    // 控制意图可能在 worker 处理结果之后改写，按重读的阶段裁决是否失败。
    fn step_migoto(&self, store: &mut Store, id: i64, step: io::Result<bool>) -> io::Result<bool> {
        let Err(error) = step else { return step };
        if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) || self.stopping() {
            return Ok(false);
        }
        let Some(mut job) = active(store, id)? else { return Ok(true) };
        if matches!(job.phase(), "cancelling" | "pausing") {
            // 没有排空证明就不能结算或清理，后续重试仍保持原意图。
            crate::logging::business::recovery("migoto", Some(id), &error.to_string());
            return Ok(false);
        }
        if matches!(job.phase(), "downloading" | "verifying" | "extracting") {
            self.set_migoto_phase(store, &mut job, ("cancelling", Some(&error.to_string())))?;
        }
        Ok(true)
    }

    // 离开校验屏障后的重启只复核已有文件，不回到网络阶段。
    fn advance_migoto(&self, job: Frozen) -> io::Result<bool> {
        if matches!(job.phase(), "verifying" | "extracting") {
            return self.publish_migoto(job);
        }
        if job.phase() == "downloading" && job.package().is_none() {
            return self.freeze_migoto(&job);
        }
        self.advance_migoto_locked(job.id())
    }

    // 阶段重读和附件提交同锁；不能根据先前快照继续被取消的工作。
    fn advance_migoto_locked(&self, id: i64) -> io::Result<bool> {
        let mut store = self.ledger()?;
        if self.stopping() {
            return Ok(false);
        }
        let Some(mut job) = active(&mut store, id)? else { return Ok(true) };
        match job.phase() {
            "queued" => self.set_migoto_phase(&store, &mut job, ("downloading", None)).map(|()| true),
            "pausing" | "cancelling" => self.drain_migoto_job(&mut store, &mut job),
            "downloading" => self.transfer_migoto(&store, &mut job),
            _ => Ok(true),
        }
    }

    fn freeze_migoto(&self, job: &Frozen) -> io::Result<bool> {
        let data = UserDirs::current()?.data_dir();
        let (source, version) = job.key();
        let cached = packages::contains(&data, source, version)?;
        // GitHub 元数据请求不占下载账本锁；回写前重查用户意图。
        let resolved = (!cached).then(|| packages::resolve(&data, source, version));
        let mut store = self.ledger()?;
        let Some(mut current) = active(&mut store, job.id())? else { return Ok(true) };
        if current.phase() != "downloading" || self.stopping() {
            return Ok(true);
        }
        // 正文可能已在上一轮完成原子发布；命中时不访问远程。
        let Some(package) = resolved else {
            return self.settle_migoto(&mut store, &current, "complete").map(|_| true).map_err(retry);
        };
        let package = package?;
        let root = store.root.clone();
        // 预留全组编号后再公开不可变计划，崩溃最多留下空号。
        let first = task_cache::reserve_range(&root, package.members(), store.connection()?)?;
        current.freeze(package, first)?;
        Ok(true)
    }

    fn transfer_migoto(&self, store: &Store, job: &mut Frozen) -> io::Result<bool> {
        let members = self.migoto_transfers(job)?;
        let count = job.package().ok_or_else(missing_plan)?.members();
        for (index, task) in members.iter().take(count).enumerate() {
            let Some(task) = task else { return self.submit_migoto_asset(job, index) };
            if task.phase != Phase::Completed {
                return self.observe_migoto_asset(store, job, task);
            }
        }
        // 进入校验前所有附件都已有终态；之后不允许迟到的暂停或取消。
        self.set_migoto_phase(store, job, ("verifying", None))?;
        Ok(true)
    }

    // 提交持有父阶段锁，同时固定目标目录，避免同名路径替换。
    fn submit_migoto_asset(&self, job: &Frozen, index: usize) -> io::Result<bool> {
        let parent = job.destination(index, true)?;
        let submitted = self.manager.submit_game_member(job, index, &parent);
        submitted.map_err(io::Error::other)?;
        Ok(false)
    }

    fn observe_migoto_asset(&self, store: &Store, job: &mut Frozen, task: &crate::server::download::TaskSnapshot) -> io::Result<bool> {
        // 网络重试耗尽需要用户明确继续；普通恢复暂停则可随父任务接回。
        if let (Phase::Paused, Some(DownloadError::NetworkPaused(reason))) = (task.phase, task.error.as_deref()) {
            self.set_migoto_phase(store, job, ("paused", Some(reason)))?;
            return Ok(true);
        }
        match task.phase {
            Phase::Paused => {
                let resumed = self.manager.resume(task.id);
                resumed.map_err(io::Error::other)?;
            }
            Phase::Failed | Phase::Cancelled | Phase::RecoveryConflict => {
                return Err(io::Error::other(
                    task.error.as_ref().map_or_else(|| format!("3DMigoto 附件传输异常：{:?}", task.phase), |error| error.to_string()),
                ));
            }
            _ => (),
        }
        self.sample_migoto(store, job, false)?;
        Ok(false)
    }

    // 手动暂停保留已写的范围；取消或失败只在所有写入者静止后结算。
    pub(super) fn drain_migoto_job(&self, store: &mut Store, job: &mut Frozen) -> io::Result<bool> {
        let cancel = job.phase() == "cancelling";
        if !self.drain_migoto(job, cancel)? {
            return Ok(false);
        }
        if cancel {
            let phase = if job.error().is_some() { "failed" } else { "cancelled" };
            self.settle_migoto(store, job, phase).map(|_| true).map_err(retry)
        } else {
            self.set_migoto_phase(store, job, ("paused", None)).map(|()| true)
        }
    }

    // 交给解包器的是已核对的文件描述符，不是验证后可能被替换的路径。
    fn checked_migoto_asset(&self, job: &Frozen, index: usize) -> io::Result<File> {
        let mut file = job.open_asset(index)?;
        let fresh = self.manager.game_member_proof(job, index, &file)?;
        if !fresh {
            let package = job.package().ok_or_else(missing_plan)?;
            package.verify(index, &mut file)?;
        }
        Ok(file)
    }

    // 整组资源可用后才写成完成；成功前的崩溃仍能从原任务接管。
    fn publish_migoto(&self, mut job: Frozen) -> io::Result<bool> {
        let dirs = UserDirs::current()?;
        let (source, version) = job.key();
        // 崩溃在发布与历史提交之间时，核对既有收据，不重复解包。
        if !packages::contains(&dirs.data_dir(), source, version)? {
            self.unpack_migoto(&dirs, &mut job)?;
        }
        let mut store = self.ledger()?;
        self.settle_migoto(&mut store, &job, "complete").map(|_| true).map_err(retry)
    }

    fn unpack_migoto(&self, dirs: &UserDirs, job: &mut Frozen) -> io::Result<()> {
        let zip = self.checked_migoto_asset(job, 0)?;
        let count = job.package().ok_or_else(missing_plan)?.members();
        let manifest = (count == 2).then(|| self.checked_migoto_asset(job, 1)).transpose()?;
        // 解包阶段落盘后归还账本，再调用应用私有的原子发布器。
        {
            let store = self.ledger()?;
            self.set_migoto_phase(&store, job, ("extracting", None)).map_err(retry)?;
        }
        let plan = job.package().ok_or_else(missing_plan)?;
        packages::publish(&dirs.open_data_dir()?, plan, (zip, manifest))
    }

    // 已提交历史的任务只重放清理，不能再进入队列。
    fn replay_migoto_retirement(&self) -> io::Result<()> {
        let mut store = self.ledger()?;
        for id in task_cache::entries(&store.root)? {
            let Some(job) = Frozen::find(&store.root, id)? else { continue };
            if job.matches_history(store.connection()?)? {
                self.retire_migoto(&job);
            }
        }
        Ok(())
    }

    // 底层先校验每个附件的归属；保留未确认的日志与替换物。
    pub(super) fn retire_migoto(&self, job: &Frozen) {
        let retired = if job.package().is_some() { self.manager.retire_migoto_members(job) } else { Ok(()) };
        if let Err(error) = retired.and_then(|()| job.retire()) {
            crate::logging::business::recovery("migoto", Some(job.id()), &error.to_string());
        }
    }
}

// 重启优先接管已占槽的任务；队列中其后的任务仍保持父编号顺序。
fn next(store: &mut Store) -> io::Result<Option<Frozen>> {
    let (mut queued, mut started) = (None, None);
    scan(store, None, |job| {
        match job.phase() {
            "paused" => (),
            "queued" => {
                queued.get_or_insert(job);
            }
            _ => started = Some(job),
        }
        Ok(started.is_none())
    })?;
    Ok(started.or(queued))
}

fn missing_plan() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "3DMigoto 附件计划未冻结")
}

// 结算写失败不能反向标记已发布版本失败；后续重试重新对账。
fn retry(error: io::Error) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, error)
}
