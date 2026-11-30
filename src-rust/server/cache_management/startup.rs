//! 组件工人分别报告本类重放完成。后台线程在真正需要清理时核对迁移及业务恢复，不占用窗口初始化。
use super::{Host, signals::Signals};
use crate::server::{filesystem::locations, game_install::service::Service, resource_updater};
use std::{
    collections::BTreeSet,
    io,
    time::{Duration, Instant},
};

#[derive(Default)]
pub(super) struct Startup {
    // 只有应用入口能安排这一轮，并且仅在实际开始执行时消费。
    requested: bool,
    // 三类组件各自持锁回放，不能由一个类别的就绪替其他类别放行。
    components: BTreeSet<&'static str>,
    failure: Option<String>,
    // 成功核对下载、安装、资源和布局后，在当前宿主持有的布局租约内生效。
    recovered: bool,
    // 迁移或原业务锁暂不可用时，重复检查会延后。
    retry: Option<Instant>,
}

impl Host {
    pub(crate) fn request_startup(&self) -> io::Result<()> {
        // 独立 Electron 宿主与 Rust 桌面入口可安排启动检查。一次性组件 CLI 不安排。
        if self.active().is_ok_and(|policy| policy.enabled && policy.on_startup) {
            self.lock()?.startup.requested = true;
        }
        Ok(())
    }

    pub(crate) fn component_ready(&self, kind: &'static str) {
        if let Ok(mut run) = self.lock() {
            run.startup.components.insert(kind);
        }
    }

    pub(crate) fn component_failed(&self, kind: &str, error: &io::Error) {
        if let Ok(mut run) = self.lock() {
            run.startup.failure = Some(format!("{kind} 恢复失败：{error}"));
        }
    }

    fn recovery_gate(&self, games: &Service) -> io::Result<bool> {
        // 工人尚未取得某一类别的锁时，套接字可以正常服务查询。
        let run = self.lock()?;
        if let Some(reason) = &run.startup.failure {
            return Err(io::Error::other(reason.clone()));
        }
        if run.startup.components.len() != 3 {
            return Ok(false);
        }
        drop(run);
        // DownloadManager 在启动工作线程之前同步完成账本恢复；游戏还可能有旧发布等待结算。
        let _lease = locations::storage_session(false)?;
        locations::cache_layout_ready()?;
        if !games.cache_recovery_ready()? {
            return Ok(false);
        }
        resource_updater::cache_recovery_ready()
    }

    pub(super) fn triggers(&self, watch: &mut Signals, games: &Service) -> io::Result<bool> {
        let sources = watch.poll()?;
        let run = self.lock()?;
        let startup = run.startup.requested;
        // 双开关只控制应用启动事件。后续真实结算也要经过同一个恢复屏障。
        if !startup && sources.is_empty() {
            return Ok(false);
        }
        let recovered = run.startup.recovered;
        let wait = run.startup.waiting(Instant::now());
        drop(run);
        let mut names: Vec<_> = sources.iter().map(|s| s.name()).collect();
        if startup {
            names.push("startup");
        }
        if wait || (!recovered && !self.check_recovery(games, &names)?) {
            watch.defer(sources);
            return Ok(false);
        }
        if !self.begin_automatic(names)? {
            // 手动任务优先，启动请求保留到真正进入自动轮次才消费。
            watch.defer(sources);
            return Ok(false);
        }
        self.lock()?.startup.requested = false;
        Ok(true)
    }

    fn check_recovery(&self, games: &Service, triggers: &[&'static str]) -> io::Result<bool> {
        let result = self.recovery_gate(games);
        let mut run = self.lock()?;
        match result {
            Ok(true) => {
                run.startup.recovered = true;
                run.startup.retry = None;
                Ok(true)
            }
            outcome => {
                // 忙锁以及可修复的外盘故障允许稍后重新核对，不以超时授予清理资格。
                run.startup.retry = Some(Instant::now() + Duration::from_secs(1));
                run.auto_status.triggers = triggers.to_vec();
                if let Err(error) = outcome {
                    run.fail_automatic_preflight(&error);
                } else {
                    run.auto_status.phase = "idle";
                    run.auto_status.issue = None;
                    run.auto_status.operation_id = None;
                }
                Ok(false)
            }
        }
    }
}

impl Startup {
    fn waiting(&self, now: Instant) -> bool {
        self.retry.is_some_and(|retry| now < retry)
    }
}
