//! 业务结算只通知宿主。自动盘点和手动操作共用工作线程、所有权证据和解绑接口。
use super::{
    Host,
    clean::Batch,
    policy::Policy,
    results::Progress,
    run::Run,
    signals::{POLL, Signals},
};
use crate::{
    logging::{Event, Level},
    server::{download::DownloadManager, game_install::service::Service},
};
use std::{
    io,
    sync::{Arc, MutexGuard},
    time::SystemTime,
};

pub(super) fn report(error: &io::Error, id: Option<&str>) {
    let mut event =
        Event::new(Level::Warning, ("cache_management", "automatic_failed"), "自动缓存清理未完成").with_error("CACHE_AUTOMATIC", error);
    event.operation_id = id.map(str::to_owned);
    event.record();
}

pub(super) fn listener(active: &io::Result<Policy>) -> io::Result<Option<Signals>> {
    if !active.as_ref().is_ok_and(|policy| policy.enabled) {
        return Ok(None);
    }
    // 自动调度初始化失败仅影响后台策略，仍允许用户查询和手动操作。
    Signals::acquire().map(Some)
}

impl Host {
    // 读状态不发起扫描，即使多个可见窗口同时查询也不会唤醒磁盘。
    pub(super) fn auto_status(&self) -> io::Result<serde_json::Value> {
        Ok(serde_json::to_value(&self.lock()?.auto_status)?)
    }

    pub(super) fn wait(&self, timed: bool) -> io::Result<MutexGuard<'_, Run>> {
        // 禁用时永久等待用户命令，避免空闲轮询。
        let run = self.lock()?;
        if timed {
            // 开启自动清理时只读取四份通知的身份，无业务结算时不访问缓存正文。
            let (run, _) = self.ready.wait_timeout_while(run, POLL, Run::idle).map_err(|_| io::Error::other("等待缓存结算通知失败"))?;
            return Ok(run);
        }
        self.ready.wait_while(run, Run::idle).map_err(|_| io::Error::other("等待缓存操作失败"))
    }

    pub(super) fn tick(&self, watch: Option<&mut Signals>, services: (&DownloadManager, &Service)) -> io::Result<()> {
        // 禁用自动策略的工作线程仅响应显式操作。
        let Some(watch) = watch else {
            return Ok(());
        };
        match self.triggers(watch, services.1) {
            Ok(true) => (),
            Ok(false) => return Ok(()),
            Err(error) => {
                self.lock()?.fail_automatic_preflight(&error);
                return Ok(());
            }
        }
        let result = self.auto_cycle(services);
        self.end_automatic(result)
    }

    fn end_automatic(&self, result: io::Result<()>) -> io::Result<()> {
        // 本轮结束后释放自动状态，新到结算可合并到下一轮。
        let mut run = self.lock()?;
        run.automatic = false;
        if let Err(error) = result {
            if run.phase == "scanning" {
                run.finish(Err(io::Error::new(error.kind(), error.to_string())));
            }
            run.fail_automatic(&error);
        }
        Ok(())
    }

    // 手动请求先入队时不改变其操作号，通知延后处理。
    pub(super) fn begin_automatic(&self, triggers: Vec<&'static str>) -> io::Result<bool> {
        let mut run = self.lock()?;
        if !run.idle() {
            return Ok(false);
        }
        let id = run.next_id(SystemTime::now())?;
        run.auto_status.begin(id, triggers);
        run.queue_scan("automatic")?;
        // 自动轮次由调用者立即执行。手动查询仍能看到正在进行的真实扫描。
        run.pending = false;
        run.automatic = true;
        Ok(true)
    }

    fn auto_cycle(&self, services: (&DownloadManager, &Service)) -> io::Result<()> {
        let policy = self.active()?;
        // 发布本次真实盘点，包括未超限或仅剩保护项的情况。
        let scanned = self.build_snapshot(SystemTime::now())?;
        let mut run = self.lock()?;
        run.finish(Ok(scanned));
        let batch = Batch::capacity(Arc::clone(run.snapshot()?), policy.limit());
        if batch.indices.is_empty() {
            run.auto_status.scan_id = Some(run.id.clone());
            run.publish_auto();
            return Ok(());
        }
        let id = run.auto_status.id()?;
        let key = run.auto_status.triggers.join(",");
        run.auto_status.clean_id = Some(id.clone());
        run.clean = Some(Progress::new(id, key, batch.indices.len()));
        run.auto_status.phase = "cleaning";
        drop(run);
        self.run_batch(batch, services)?;
        let mut run = self.lock()?;
        // 真正解绑后的重扫仍走正常队列，观察者拿到 complete 就可以直接读页。
        // 到达目标以后未尝试的候选不列入已完成批次的处理总数。
        let progress = run.progress()?;
        if progress.phase == "complete" {
            progress.total = progress.processed;
        }
        // 删除失败仍然重扫，保留失败反馈并给出最近的实际占用。
        let failure = progress.failure();
        run.auto_status.scan_id = Some(run.id.clone());
        if let Some(reason) = failure {
            run.auto_status.failed(reason);
        } else {
            run.auto_status.phase = "scanning";
        }
        Ok(())
    }
}
