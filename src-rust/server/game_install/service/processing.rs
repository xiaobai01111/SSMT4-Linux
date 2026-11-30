//! 从冻结到发布只经过父任务交接；
//! 恢复发布不走下载或解包分支，更不会触发确认向导。

use super::{
    Service,
    deploy::Deployment,
    invalid,
    manifest::{self, Plan},
    transfer::{self, Outcome, Verified},
    worker::{Work, retry},
};
use crate::server::{download::DownloadManager, task_cache};
use std::io;

impl Work {
    fn load(&self) -> io::Result<Plan> {
        let plan = Plan::load(&self.dir, self.job.sha()?)?;
        self.job.check_plan(&plan)?;
        Ok(plan)
    }
}

impl Service {
    pub(super) fn freeze(&self, work: &Work) -> io::Result<()> {
        let r = &work.job;
        let c = &r.selection;
        let plan = manifest::freeze(&r.game_id, (&c.channel, &c.quality), &r.revision)?;
        r.check_plan(&plan)?;
        i64::try_from(plan.total_size).map_err(|_| io::Error::other("资源总量超过持久安装登记上限"))?;
        // 先写计划与编号高水位；父任务未同步以下摘要前，没有任何成员可以联网。
        let sha = plan.save(&work.dir)?;
        let mut state = self.lock()?;
        let super::State { active, receipts: db, .. } = &mut *state;
        let Some(slot) = active.get_mut(&r.id) else {
            return Ok(());
        };
        if slot.record.phase != "resolving" {
            return Ok(());
        }
        let count = plan.assets.len();
        let conn = db.read_connection().map_err(io::Error::other)?;
        let first = task_cache::reserve_range(&self.root, count, conn)?;
        slot.persist((&self.root, db), |r| {
            r.plan_sha256 = Some(sha);
            r.first_transfer = Some(first);
            r.transfer_count = count;
            r.snowflake_transfers = true;
            r.total = Some(plan.total_size);
            r.phase = "downloading".into();
        })?;
        Ok(())
    }

    fn progress(&self, id: i64, (received, total, (rate, disk_rate)): (u64, u64, (u64, u64))) -> io::Result<()> {
        let mut state = self.lock()?;
        // 宿主退出时底层排空当前窗口，保留 downloading 或先前用户写入的暂停意图供重启。
        if state.closed {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "宿主正在退出"));
        }
        let (slot, db) = state.editing(id)?;
        if slot.record.total != Some(total) || received > total {
            return Err(invalid());
        }
        (slot.received, slot.rate, slot.disk_rate) = (received, rate, disk_rate);
        slot.sample(db, false)
    }

    pub(super) fn transfer(&self, manager: &DownloadManager, work: &Work) -> io::Result<()> {
        let id = work.job.id;
        let progress = |bytes, total, rate| self.progress(id, (bytes, total, rate));
        let report = |value| self.install_progress(id, value);
        let outcome = transfer::download(manager, (&self.root, id), (progress, &report))?;
        match outcome {
            Outcome::Paused { reason, received } => self.finish_pause(id, reason, received),
            Outcome::Cancelled => self.finish_cancellation(id),
            // 最后一个成员发布后，仍须在父任务锁内确认没有迟到的暂停。
            Outcome::Ready(proof) if self.begin_install(id)? => self.stage(manager, work, Some(&proof)),
            Outcome::Ready(_) => Ok(()),
        }
    }

    fn finish_cancellation(&self, id: i64) -> io::Result<()> {
        let mut state = self.lock()?;
        // 成员排空不是取消授权；只能结算父日志中已经提交的取消命令。
        if state.slot(id)?.record.phase != "cancelling" {
            return Err(invalid());
        }
        self.end(&mut state, id, ("cancelled", None)).map(drop).map_err(retry)
    }

    pub(super) fn finish_pause(&self, id: i64, reason: Option<String>, received: u64) -> io::Result<()> {
        let mut state = self.lock()?;
        let (slot, db) = state.editing(id)?;
        // 排空途中用户可升级为取消。
        // 下一轮兑现已提交的取消命令，不回退成暂停。
        if slot.record.phase == "cancelling" {
            return Ok(());
        }
        if !matches!(slot.record.phase.as_str(), "downloading" | "pausing") {
            return Err(invalid());
        }
        // 停到一半崩溃时，原因和已确认字节必须来自同一轮排空，而不是旧的轮询采样。
        slot.persist((&self.root, db), |r| {
            r.phase = "paused".into();
            r.error = reason;
            r.received = received;
        })
        .map_err(retry)?;
        slot.rate = 0;
        self.wake.notify_all();
        Ok(())
    }

    // 暂停/取消同样争抢这把锁；
    // 只有仍持有效下载意图的工人才可越过安装边界。
    fn begin_install(&self, id: i64) -> io::Result<bool> {
        let mut state = self.lock()?;
        if state.closed {
            return Ok(false);
        }
        let (slot, db) = state.editing(id)?;
        if slot.record.phase != "downloading" {
            return Ok(false);
        }
        slot.persist((&self.root, db), |r| {
            r.phase = "verifying".into();
            r.received = r.total.unwrap_or(0);
        })
        .map_err(retry)?;
        Ok(true)
    }

    fn install_progress(&self, id: i64, value: super::super::progress::InstallProgress) {
        if let Ok(mut state) = self.lock()
            && let Ok((slot, db)) = state.editing(id)
            && matches!(slot.record.phase.as_str(), "downloading" | "verifying" | "extracting")
        {
            slot.progress = Some(value);
            if let Err(e) = slot.sample(db, value.boundary) {
                crate::logging::business::recovery("game_install", Some(id), &e.to_string());
            }
        }
    }

    pub(super) fn stage(&self, manager: &DownloadManager, work: &Work, proof: Option<&Verified>) -> io::Result<()> {
        let saved;
        // 同一轮直接借用校验者持有的计划；
        // 跨进程才从磁盘重新核对冻结字节。
        let plan = match proof {
            Some(v) => v.plan(),
            None => {
                saved = work.load()?;
                &saved
            }
        };
        work.job.check_plan(plan)?;
        let id = work.job.id;
        let extracts = plan.install.unpacked_bytes().is_some();
        let from = self.staging_phase(id, extracts)?;
        let report = |value| self.install_progress(id, value);
        let mut deployment = Deployment::open(id, plan, work.job.sha()?)?;
        deployment.report = &report;
        let next = deployment.prepare(manager, proof)?.next_phase();
        // prepare 已经写完候选身份及收据。
        // 先同步父阶段才能无覆盖发布。
        if !self.transition(id, (from, next)).map_err(retry)? {
            return Err(invalid());
        }
        if next == "publishing" {
            // 正常路径沿用手中的计划；断电后的分派只从 publishing 继续。
            deployment.publish()?;
            self.complete(id).map_err(retry)?;
        }
        Ok(())
    }

    fn staging_phase(&self, id: i64, archive: bool) -> io::Result<&'static str> {
        if !archive {
            return Ok("verifying");
        }
        // 恢复时可能本来就在 extracting，不能因此回到可接受暂停的阶段。
        self.transition(id, ("verifying", "extracting")).map_err(retry)?;
        Ok("extracting")
    }

    pub(super) fn publish(&self, work: &Work) -> io::Result<()> {
        let r = &work.job;
        // 查询配置库失败不能反向证明「还没有登记」；
        // 保留发布意图等下次对账。
        if Self::published(r).map_err(retry)? {
            return self.complete(r.id).map_err(retry);
        }
        // 未结算时才需要冻结计划；已经卸载的旧任务绝不重开向导或候选。
        let plan = work.load()?;
        let deployment = Deployment::open(r.id, &plan, r.sha()?)?;
        match r.attempt.as_deref() {
            Some(token) => deployment.finish_installer(token)?,
            None => deployment.publish()?,
        }
        self.complete(r.id).map_err(retry)
    }
}
