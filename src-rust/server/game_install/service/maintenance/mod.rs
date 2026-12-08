//! 维护串行读写已登记的安装。
//! 附加文件经共享下载服务暂存，关窗不会放弃已接受的操作。

mod history;
use super::{Database, Service, invalid, registry::Installed};
use crate::logging::{Event, Level};
use crate::server::download::DownloadManager;
use crate::server::game_install::{guard, imports, rules, uninstall, verification};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, fs::File, io};

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Verify,
    Uninstall,
    Apply,
    Restore,
}

// 终态在工人完成时固定。重试写入回执不应重复记录同一个故障。
enum Outcome {
    Complete(Option<u64>),
    Interrupted(String),
    Failed(String, Option<&'static str>),
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Maintenance {
    // 修订只在接单和持久回执之间校验，不作为客户端再次确认的凭据。
    #[serde(skip)]
    revision: String,
    job_id: String,
    // 逐次校验使用持久行号，不把同一安装的最近一次维护当成本轮回执。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    run_id: Option<String>,
    action: Action,
    phase: String,
    processed_files: u64,
    // 只在成功终结时提供总数；失败不能把已经处理的部分计数当成完整结果。
    verified_files: Option<u64>,
    error: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error_code: Option<String>,
}

impl Maintenance {
    // 另一次预览的确认不能复用正在执行的旧修订。
    fn matches(&self, id: &str, action: Action, revision: &str) -> bool {
        (self.phase.as_str(), self.job_id.as_str(), self.action, self.revision.as_str()) == ("running", id, action, revision)
    }
    // 最终状态和已处理计数随同一次维护回执保存。
    fn finish(&mut self, result: &Outcome) {
        self.phase = match result {
            Outcome::Complete(count) => {
                self.verified_files = *count;
                "complete"
            }
            Outcome::Interrupted(reason) => {
                self.error = Some(reason.clone());
                "interrupted"
            }
            Outcome::Failed(reason, code) => {
                self.error = Some(reason.clone());
                self.error_code = code.map(str::to_owned);
                "failed"
            }
        }
        .into();
    }
}

// 待处理槽在领取时清空；直到工人写回终态，
// 报告仍标记占用，不能插入第二个动作。
#[derive(Default)]
pub(super) struct Worklist {
    pending: Option<Pending>,
    reports: HashMap<String, Maintenance>,
}

struct Pending {
    run: i64,
    record: Installed,
    action: Action,
    revision: String,
    _lease: File,
}

impl Pending {
    fn outcome(&self, result: io::Result<Option<u64>>) -> Outcome {
        let error = match result {
            Ok(count) => return Outcome::Complete(count),
            // 校验按宿主退出信号主动中断，不把正常停止记为新的业务错误。
            Err(error) if self.action == Action::Verify && error.kind() == io::ErrorKind::Interrupted => {
                return Outcome::Interrupted(error.to_string());
            }
            Err(error) => error,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let mut event = Event::new(Level::Error, ("game_install", "maintenance_failed"), "游戏维护未完成")
            .with_error("GAME_MAINTENANCE", &error)
            .with_task(self.record.job_id);
        event.game_id = Some(self.record.game_id.clone());
        event.operation_id = Some(id.clone());
        event.record();
        Outcome::Failed(format!("{error} [诊断 {id}]"), crate::UiIssue::from_io(&error).map(|issue| issue.code))
    }

    fn run(
        &self,
        manager: &DownloadManager,
        (stopping, progress): (&dyn Fn() -> bool, &mut dyn FnMut() -> io::Result<()>),
    ) -> io::Result<Option<u64>> {
        // 只有整文件校验能提供可靠的条目计数；
        // 其他动作使用自己的变更日志。
        let applied = match self.action {
            Action::Verify => {
                // 文件读取结束时仍须是最初受理的登记。
                let count = verification::verify(&self.record, (stopping, progress))?;
                if rules::installed(&self.record.game_id, self.record.job_id)? != self.record {
                    return Err(io::Error::other("校验期间安装登记已改变"));
                }
                return Ok(Some(count));
            }
            Action::Apply => rules::apply(&self.record, &self.revision, manager),
            Action::Restore => rules::restore(&self.record),
            // 卸载凭据绑定游戏和安装代次，执行时由登记重新核对目录所有权。
            Action::Uninstall => uninstall::remove_installation(&self.record),
        };
        applied.map(|()| None)
    }
}

impl Worklist {
    fn has_running(&self) -> bool {
        self.reports.values().any(|report| report.phase == "running")
    }

    fn current(&self, game: &str, id: &str, choice: (Action, &str)) -> Option<Maintenance> {
        let report = self.reports.get(game)?;
        report.matches(id, choice.0, choice.1).then(|| report.clone())
    }

    pub(super) fn report(&self, game: &str) -> Option<Maintenance> {
        let latest = self.reports.get(game);
        latest.cloned()
    }
    pub(super) fn forget(&mut self, game: &str) {
        drop(self.reports.remove_entry(game));
    }
    pub(super) fn running(&self, game: &str) -> bool {
        self.reports.get(game).is_some_and(|r| r.phase == "running")
    }

    fn schedule(&mut self, (db, record): (&Database, Installed), action: Action, revision: String) -> io::Result<Maintenance> {
        // 重复点击只观察同一进行中的操作，
        // 不把旧卸载确认套用到重装后的游戏。
        let id = record.job_id.to_string();
        if let Some(report) = self.current(&record.game_id, &id, (action, &revision)) {
            return Ok(report);
        }
        if self.has_running() {
            return Err(io::Error::other("其他维护操作正在进行，请稍后重试"));
        }
        // 接单前取得游戏锁，直到维护的磁盘操作及终态提交全部完成才释放。
        let lease = guard::game(&record.game_id)?;
        let mut result = Maintenance {
            revision: revision.clone(),
            job_id: id,
            run_id: None,
            action,
            phase: "running".into(),
            processed_files: 0,
            verified_files: None,
            error: None,
            error_code: None,
        };
        // 接单回执先落库，再允许工人取得文件系统操作权。
        let run = Self::begin(db, (&record.game_id, record.job_id), &result)?;
        result.run_id = Some(run.to_string());
        self.reports.insert(record.game_id.clone(), result.clone());
        self.pending = Some(Pending { run, record, action, revision, _lease: lease });
        Ok(result)
    }
}

impl Service {
    pub(crate) fn maintain(&self, (game, id): (&str, i64), action: Action, revision: String) -> io::Result<Maintenance> {
        let mut state = self.lock()?;
        state.require_open()?;
        if state.game(game).is_some() {
            return Err(io::Error::other("游戏安装任务尚未结算"));
        }
        // 外部绑定不是卸载凭据；关联的官方启动器也须先解除关联才能移除。
        if action == Action::Uninstall && imports::lookup(state.receipts.read_connection().map_err(io::Error::other)?, game)?.is_some() {
            return Err(io::Error::other("请先解除外部游戏目录关联，再卸载受管安装"));
        }
        // 只认当前登记，不用目录存在、旧成功历史或界面传来的位置作为授权。
        let record = rules::installed(game, id)?;
        let super::State { maintenance, receipts, .. } = &mut *state;
        let report = maintenance.schedule((receipts, record), action, revision)?;
        self.wake.notify_all();
        Ok(report)
    }

    pub(crate) fn game_verification_status(&self, game: (&str, i64), run: i64) -> io::Result<Maintenance> {
        Worklist::verification(&self.lock()?.receipts, game, run)
    }

    fn next_maintenance(&self) -> io::Result<Option<Pending>> {
        let mut state = self.lock()?;
        // 开始退出后仍须拿走已应答的卸载；
        // 只读校验则在下次读取前中断。
        while state.maintenance.pending.is_none() && !state.closed {
            state = self.wake.wait(state).map_err(|_| invalid())?;
        }
        Ok(state.maintenance.pending.take())
    }

    fn maintenance_sample(&self, work: &Pending, files: u64, result: Option<&Outcome>) -> io::Result<()> {
        let state = &mut *self.lock()?;
        let report = state.maintenance.reports.get_mut(&work.record.game_id).ok_or_else(invalid)?;
        // 写库成功之前保持旧快照，
        // 让观察者看到和重开宿主后一致的阶段。
        let mut next = Maintenance { processed_files: files, ..report.clone() };
        if let Some(done) = result {
            next.finish(done);
        }
        Worklist::save(&state.receipts, work.run, &next)?;
        *report = next;
        Ok(())
    }

    // 只重试结算回执，绝不再次执行已经返回的卸载、还原或修改操作。
    fn finish_maintenance(&self, work: &Pending, files: u64, result: &Outcome) -> io::Result<()> {
        while let Err(error) = self.maintenance_sample(work, files, Some(result)) {
            if self.lock()?.closed {
                return Err(error);
            }
            crate::logging::business::recovery("game_install", Some(work.record.job_id), &error.to_string());
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
        Ok(())
    }

    pub(crate) fn run_maintenance(&self, manager: &DownloadManager, stopping: &dyn Fn() -> bool) -> io::Result<()> {
        while let Some(work) = self.next_maintenance()? {
            // 哈希和删除均不持队列锁，
            // 让用户仍能查看进度、控制其他游戏的下载。
            // 只在完整校验一个文件后推进，读取出错的文件不会计入。
            let mut files = 0;
            let mut last = std::time::Instant::now();
            let result = work.run(
                manager,
                (stopping, &mut || {
                    files += 1;
                    if last.elapsed().as_secs() > 0 {
                        self.maintenance_sample(&work, files, None)?;
                        last = std::time::Instant::now();
                    }
                    Ok(())
                }),
            );
            // 原动作退出后只重试持久化；诊断号须在进入重试前固定。
            self.finish_maintenance(&work, files, &work.outcome(result))?;
        }
        Ok(())
    }
}
