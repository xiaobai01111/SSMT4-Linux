//! 套接字只交付短回执。单一盘点线程在宿主退出时随下载服务一起收尾。

use super::{
    Source,
    clean::Batch,
    policy::Policy,
    results::{Progress, Row},
    run::Run,
};
use crate::server::{download::DownloadManager, game_install::service::Service};
use serde_json::{Value, json};
use std::{
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::SystemTime,
};

pub(crate) struct Host {
    active: io::Result<Policy>,
    state: Mutex<Run>,
    pub(super) ready: Condvar,
    // 监听租约跟随唯一宿主，后台线程只取一次。
    signals: Mutex<Option<super::signals::Signals>>,
}

impl Host {
    pub(crate) fn configured() -> Self {
        // 缓存设置故障单独向设置页报告，仍允许下载中心启动和处理其他操作。
        Self::with_policy(Policy::load())
    }

    pub(super) fn with_policy(active: io::Result<Policy>) -> Self {
        let listener = super::automatic::listener(&active);
        let enabled = active.as_ref().is_ok_and(|p| p.enabled);
        let state = Run::with_automatic(enabled, listener.as_ref().err());
        Self { signals: Mutex::new(listener.ok().flatten()), active, state: Mutex::new(state), ready: Condvar::new() }
    }

    pub(super) fn active(&self) -> io::Result<Policy> {
        self.active.as_ref().copied().map_err(|error| io::Error::new(error.kind(), error.to_string()))
    }

    pub(super) fn settings(&self, saved: io::Result<Policy>) -> Value {
        Policy::settings(&self.active, saved)
    }

    // 中毒的锁作为操作错误回报，避免继续发布部分构造的扫描结果。
    pub(super) fn lock(&self) -> io::Result<MutexGuard<'_, Run>> {
        self.state.lock().map_err(|_| io::Error::other("缓存盘点状态锁异常"))
    }

    // 分配编号和入队在同一把锁内，两个窗口不会各自启动一次枚举。
    pub(crate) fn start(&self) -> io::Result<Value> {
        // 关闭后不再收单，活动任务仍可在退出屏障内收尾。
        let mut run = self.lock()?;
        if run.closed {
            return Err(io::Error::other("缓存宿主正在关闭"));
        }
        if run.phase == "scanning" {
            return Ok(json!({"operationId":run.id}));
        }
        run.available()?;
        run.queue_scan("manual")?;
        self.ready.notify_one();
        Ok(json!({"operationId":run.id}))
    }

    pub(super) fn clean_safe(&self, scan: &str, source: Option<Source>) -> io::Result<Value> {
        let mut run = self.lock()?;
        // 同一扫描上重试只复用同一分类的操作，不能拿缓存范围的回执确认日志。
        let key = source.map_or_else(|| scan.into(), |scope| format!("{scan}:{}", scope.name()));
        if let Some(existing) = run.clean.as_ref().and_then(|op| op.repeated(&key)) {
            return Ok(existing);
        }
        run.available()?;
        run.require(scan)?;
        let batch = Batch::safe(Arc::clone(run.snapshot()?), source);
        self.enqueue(&mut run, &key, batch)
    }

    // 任一手动入口在同一把锁内登记进度、消费确认并唤醒后台。
    pub(super) fn enqueue(&self, run: &mut Run, key: &str, batch: Batch) -> io::Result<Value> {
        let id = run.next_id(SystemTime::now())?;
        run.clean = Some(Progress::new(id.clone(), key.into(), batch.indices.len()));
        run.batch = Some(batch);
        run.preview = None;
        self.ready.notify_one();
        Ok(json!({"operationId":id}))
    }

    // 已完成操作仍可查询，直到同一宿主开始下一次清理。
    pub(super) fn clean_status(&self, id: &str) -> io::Result<Value> {
        self.lock()?.clean_result(id)?.status()
    }

    pub(super) fn clean_page(&self, id: &str, offset: usize) -> io::Result<Value> {
        self.lock()?.clean_result(id)?.page(offset)
    }

    pub(crate) fn status(&self, id: &str) -> io::Result<Value> {
        let run = self.lock()?;
        run.require(id)?;
        // 短回执限制诊断条数，同时返回总条数以表明是否截断。
        let mut result = json!({"operationId":run.id,"phase":run.phase,"processed":run.processed,
            "issues":run.issues.iter().take(32).collect::<Vec<_>>(),"issueCount":run.issues.len()});
        if let Some(snapshot) = &run.snapshot
            && snapshot.issue_codes.first().is_some_and(|&(index, _)| index < 32)
        {
            let mut codes = vec![None; run.issues.len().min(32)];
            for &(index, code) in snapshot.issue_codes.iter().take_while(|&&(index, _)| index < 32) {
                codes[index] = Some(code);
            }
            result["issueCodes"] = json!(codes);
        }
        Ok(result)
    }

    pub(crate) fn page(&self, id: &str, offset: usize, source: Option<Source>) -> io::Result<Value> {
        let run = self.lock()?;
        run.require(id)?;
        run.snapshot()?.page(source, offset)
    }

    // 与读取展示页一样，只接受本轮已发布的快照。
    pub(super) fn members(&self, scan: &str, id: &str, offset: usize) -> io::Result<Value> {
        let run = self.lock()?;
        run.require(scan)?;
        run.snapshot()?.members(id, offset)
    }

    // 读取同一扫描号可重复得到一致的小计。
    pub(crate) fn summary(&self, id: &str, source: Option<Source>) -> io::Result<Value> {
        let run = self.lock()?;
        run.require(id)?;
        // 当前快照的估算与本次启动时固定的容量目标同时发布。
        Ok(run.snapshot()?.reported(self.active()?.limit(), source))
    }

    pub(crate) fn work(&self, manager: &DownloadManager, games: &Service) -> io::Result<()> {
        let mut signals = self.signals.lock().map_err(|_| io::Error::other("结算通知锁异常"))?.take();
        let services = (manager, games);
        loop {
            // 取出工作后立即释放锁，耗时扫描和删除不会阻塞进度查询。
            let job = self.wait(signals.is_some())?.next_work()?;
            match job {
                super::run::Work::Stop => return Ok(()),
                super::run::Work::Clean(batch) => self.run_batch(batch, services)?,
                super::run::Work::Scan(now) => self.finish_scan(now)?,
                super::run::Work::Idle => self.tick(signals.as_mut(), services)?,
            }
        }
    }

    // 文件系统访问期间不持状态锁，返回时再整体发布快照。
    fn finish_scan(&self, now: SystemTime) -> io::Result<()> {
        let outcome = self.build_snapshot(now);
        let mut run = self.lock()?;
        run.finish(outcome);
        run.publish_auto();
        Ok(())
    }

    // 所有回执按实际执行数增加；保留项跳过后继续处理同批其他来源。
    pub(super) fn run_batch(&self, batch: Batch, services: (&DownloadManager, &Service)) -> io::Result<()> {
        let id = self.lock()?.progress()?.operation_id.clone();
        super::audit::event(&id, (crate::logging::Level::Info, "clean_started"), "开始删除").record();
        let outcome = self.active().and_then(|policy| {
            batch.perform(services, policy.period(), |index, result| {
                let row = Row::observed(index, &batch.snapshot.items[index], result)?;
                self.lock()?.progress()?.record(row);
                Ok(())
            })
        });
        let mut run = self.lock()?;
        // 结束标记与重扫号一起发布；轮询者总能拿到与本次执行对应的后续扫描号。
        run.queue_scan("after_cleanup")?;
        let next = run.id.clone();
        let progress = run.progress()?;
        progress.rescan_id = Some(next);
        progress.phase = "complete";
        // 整批无法取得布局租约时，仍须发布失败原因及重扫号。
        if let Err(error) = outcome {
            progress.abort(error.to_string());
        }
        // 终态与回执使用同一个批次号。释放锁后再写日志，不阻塞进度查询。
        let finished = progress.terminal_event();
        drop(run);
        finished.record();
        Ok(())
    }

    pub(super) fn mark_processed(&self, count: usize) {
        self.state.lock().unwrap_or_else(|err| err.into_inner()).processed = count;
    }

    // 退出由宿主唤醒后台线程；正在执行的扫描在返回后释放布局租约。
    pub(crate) fn stop(&self) {
        let mut run = self.state.lock().unwrap_or_else(|error| error.into_inner());
        run.closed = true;
        self.ready.notify_all();
    }
}
