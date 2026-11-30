//! 下载/安装一个执行槽，另一个小槽只对账向导和排空意图。
//! 等待用户或数据库不阻塞其他游戏。

use super::{
    Record, Service, deploy,
    installer::{self, Observation},
    invalid, layout,
};
use crate::server::download::DownloadManager;
use std::{
    fs::File,
    io,
    sync::Arc,
    time::{Duration, Instant},
};

pub(super) struct Work {
    pub job: Arc<Record>,
    pub dir: Arc<File>,
}

// 两个固定槽不能同时取得同一任务，
// 即使用户在工人解锁后立即改变了意图。
fn monitor(phase: &str) -> bool {
    matches!(phase, "running_installer" | "pausing" | "cancelling" | "cancelled" | "failed")
}
pub(super) fn retry(e: io::Error) -> io::Error {
    io::Error::new(io::ErrorKind::WouldBlock, e)
}

enum Next {
    Run(Work),
    Wait(Option<Duration>),
}

impl super::State {
    // 选择最早到期的活动槽；
    // 同样的截止时间按父号排序，静止阶段不参与比较。
    fn runnable(&mut self, observing: bool) -> Option<&mut super::Slot> {
        self.active
            .values_mut()
            .filter(|s| {
                let phase = s.record.phase.as_str();
                !s.busy && !matches!(phase, "paused" | "awaiting_installer") && monitor(phase) == observing
            })
            .min_by_key(|s| (s.due, s.record.id))
    }

    fn claim_due(&mut self, observing: bool) -> Next {
        let Some(slot) = self.runnable(observing) else {
            return Next::Wait(None);
        };
        let now = Instant::now();
        if slot.due > now {
            return Next::Wait(Some(slot.due - now));
        }
        slot.busy = true;
        Next::Run(Work { job: Arc::clone(&slot.record), dir: Arc::clone(&slot.dir) })
    }
}

impl Service {
    fn sleep_until<'a>(
        &self,
        state: super::MutexGuard<'a, super::State>,
        delay: Option<Duration>,
    ) -> io::Result<super::MutexGuard<'a, super::State>> {
        match delay {
            Some(interval) => Ok(self.wake.wait_timeout(state, interval).map_err(|_| invalid())?.0),
            None => self.wake.wait(state).map_err(|_| invalid()),
        }
    }

    fn next(&self, observing: bool) -> io::Result<Option<Work>> {
        let mut state = self.lock()?;
        while !state.closed {
            // 有定时工作时等待最早截止时间，
            // 其余工人只在队列变动或退出时被唤醒。
            state = match state.claim_due(observing) {
                Next::Run(work) => return Ok(Some(work)),
                Next::Wait(delay) => self.sleep_until(state, delay)?,
            };
        }
        Ok(None)
    }

    // 独立向导的观察不占下载名额，但暂停交接可能需要借下载管理器排空旧任务。
    pub(crate) fn run(&self, manager: &DownloadManager) -> io::Result<()> {
        self.work_loop(manager, false)
    }
    pub(crate) fn observe_installers(&self, manager: &DownloadManager) -> io::Result<()> {
        self.work_loop(manager, true)
    }

    // 每轮只持有一个小型快照。
    // 队列锁必须在可能长时间等待的下载/解包之前释放。
    fn work_loop(&self, manager: &DownloadManager, observing: bool) -> io::Result<()> {
        while let Some(work) = self.next(observing)? {
            if let Err(error) = self.process(manager, &work)
                && let Err(pending) = self.on_error(&work, error)
            {
                // 无法持久化终态时保留父日志和候选，
                // 重试单个任务；不能杀掉整个执行线程。
                crate::logging::business::recovery("game_install", Some(work.job.id), &pending.to_string());
                self.delay(work.job.id, Duration::from_secs(2))?;
            }
            // 控制或观察线程此后才能接手这个父号，包括已经写入的新暂停意图。
            if let Some(slot) = self.lock()?.active.get_mut(&work.job.id) {
                slot.busy = false;
            }
            self.wake.notify_all();
        }
        Ok(())
    }

    fn delay(&self, id: i64, duration: Duration) -> io::Result<()> {
        if let Some(slot) = self.lock()?.active.get_mut(&id) {
            slot.due = Instant::now() + duration;
        }
        Ok(())
    }

    fn on_error(&self, work: &Work, error: io::Error) -> io::Result<()> {
        let mut state = self.lock()?;
        let id = work.job.id;
        if state.closed {
            return Ok(());
        }
        let Some(slot) = state.active.get_mut(&id) else {
            return Ok(());
        };
        let phase = &slot.record.phase;
        // 旧解析或旧传输抛错时，优先履行先写入的用户意图，
        // 不把已经暂停的任务反记失败。
        if phase != &work.job.phase && matches!(phase.as_str(), "pausing" | "cancelling" | "paused" | "queued") {
            return Ok(());
        }
        if error.kind() == io::ErrorKind::WouldBlock || deploy::needs_settlement(&error) || matches!(phase.as_str(), "failed" | "cancelled")
        {
            crate::logging::business::recovery("game_install", Some(id), &error.to_string());
            slot.problem = Some(format!("等待结算：{error}"));
            slot.due = Instant::now() + Duration::from_secs(2);
            return Ok(());
        }
        let message = failure(&slot.record, &error);
        self.end(&mut state, id, ("failed", Some(message)))?;
        Ok(())
    }

    fn start(&self, r: &Record) -> io::Result<()> {
        // 继续已有冻结计划时不回读游戏库，不会把新版本误归入旧任务。
        let phase = if r.plan_sha256.is_some() { "downloading" } else { "resolving" };
        self.transition(r.id, ("queued", phase)).map(drop).map_err(retry)
    }

    fn process(&self, manager: &DownloadManager, work: &Work) -> io::Result<()> {
        if work.job.phase == "queued" {
            return self.start(&work.job);
        }
        match work.job.phase.as_str() {
            "resolving" => self.freeze(work),
            "downloading" | "pausing" | "cancelling" => self.transfer(manager, work),
            _ => self.install_phase(manager, work),
        }
    }

    // 进入准备阶段以后只有幂等重放，
    // 没有网络来源、暂停或自动启动向导的分支。
    fn install_phase(&self, manager: &DownloadManager, work: &Work) -> io::Result<()> {
        let phase = work.job.phase.as_str();
        if matches!(phase, "cancelled" | "failed") {
            let mut state = self.lock()?;
            return self.finish_stop(&mut state, work.job.id).map(drop).map_err(retry);
        }
        match phase {
            "verifying" | "extracting" => self.stage(manager, work, None),
            "publishing" => self.publish(work),
            "running_installer" => self.observe(&work.job),
            _ => Err(invalid()),
        }
    }

    fn observe(&self, r: &Record) -> io::Result<()> {
        // 无同步退出回执即使已有看似正确的产物也不可进入结算。
        let token = r.attempt.as_deref().ok_or_else(invalid)?;
        match installer::observe((r.id, r.sha()?), token)? {
            Observation::Running => self.delay(r.id, Duration::from_millis(500)),
            Observation::Exited(0) => self.transition(r.id, ("running_installer", "publishing")).map(|_| ()).map_err(retry),
            Observation::Exited(code) => Err(io::Error::other(format!("安装器退出码 {code}，未登记"))),
        }
    }
}

fn action(phase: &str) -> &'static str {
    match phase {
        "resolving" => "冻结清单",
        "downloading" => "下载游戏资源",
        "extracting" => "解包",
        "running_installer" => "运行安装向导",
        "publishing" => "验收并发布",
        _ => "处理游戏资源",
    }
}

fn failure(r: &Record, cause: &io::Error) -> String {
    // 下载库只上报相对文件名和失败环节；
    // 额外预留文本长度说明需人工查看的向导现场。
    let mut text = format!("{}：{cause}", action(&r.phase));
    text.truncate(text.floor_char_boundary(1600));
    if r.attempt.is_some()
        && let Ok(paths) = layout::paths(r.id, &r.folder)
    {
        text.push_str(&format!("；现场保留在 {}，Prefix：{}", paths.game.display(), paths.prefix.display()));
    }
    text.truncate(text.floor_char_boundary(2048));
    text
}
