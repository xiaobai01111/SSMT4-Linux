//! 工作线程在同一把锁内发布操作号、进度、预览与下一次扫描，避免跨代复用。
use super::{clean::Batch, results::Progress, snapshot::Snapshot};
use crate::UiIssue;
use std::{
    io,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Default)]
pub(super) struct Run {
    pub(super) id: String,
    serial: u64,
    // 同一批次翻页期间不会因跨过午夜而突然改变保留资格。
    pub(super) scanned: Option<SystemTime>,
    // 空阶段只存在于构造后的实例，尚未扫描时没有可供查询的操作号。
    pub(super) phase: &'static str,
    pub(super) pending: bool,
    // 扫描入口、结算和清理后重扫共享队列，触发原因随同一号保留。
    pub(super) scan_reason: &'static str,
    pub(super) closed: bool,
    // 后台盘点期间可查询旧批次，但不得发起另一项删除。
    pub(super) automatic: bool,
    pub(super) startup: super::startup::Startup,
    // 轮次报告保留到下次业务触发，页面重进也能看到实际的结果。
    pub(super) auto_status: super::auto_status::AutoStatus,
    // 计数来自实际完成盘点的任务，排队和重复轮询均不会增加。
    pub(super) processed: usize,
    pub(super) snapshot: Option<Arc<Snapshot>>,
    pub(super) preview: Option<super::preview::Preview>,
    pub(super) batch: Option<Batch>,
    pub(super) clean: Option<Progress>,
    pub(super) issues: Vec<String>,
}

pub(super) enum Work {
    Stop,
    Clean(Batch),
    Scan(SystemTime),
    Idle,
}

impl Run {
    pub(super) fn with_automatic(enabled: bool, error: Option<&io::Error>) -> Self {
        let mut run = Self { auto_status: super::auto_status::AutoStatus::configured(enabled), ..Self::default() };
        if let Some(error) = error {
            run.fail_automatic_preflight(error);
        }
        run
    }

    pub(super) fn next_work(&mut self) -> io::Result<Work> {
        if self.closed {
            return Ok(Work::Stop);
        }
        if let Some(batch) = self.batch.take() {
            return Ok(Work::Clean(batch));
        }
        if !std::mem::take(&mut self.pending) {
            return Ok(Work::Idle);
        }
        // 请求被消费后仍保留扫描阶段和操作号，重复点击可继续追踪该批次。
        self.scanned.map(Work::Scan).ok_or_else(|| io::Error::other("扫描时间缺失"))
    }

    pub(super) fn draft(&mut self, id: &str) -> io::Result<&mut super::preview::Preview> {
        self.preview
            .as_mut()
            .filter(|p| p.id == id)
            .ok_or_else(|| io::Error::other(UiIssue::new("CACHE_PREVIEW_EXPIRED", "缓存清理预览已过期")))
    }

    // 唤醒信号可能早于开始等待，谓词始终在同一状态锁内检查。
    pub(super) fn idle(&mut self) -> bool {
        !self.pending && self.batch.is_none() && !self.closed
    }

    pub(super) fn progress(&mut self) -> io::Result<&mut Progress> {
        self.clean.as_mut().ok_or_else(|| io::Error::other("清理操作未登记"))
    }

    pub(super) fn clean_result(&self, id: &str) -> io::Result<&Progress> {
        self.clean
            .as_ref()
            .filter(|op| op.operation_id == id)
            .ok_or_else(|| io::Error::other(UiIssue::new("CACHE_CLEANUP_EXPIRED", "清理操作号已过期")))
    }

    // 同时最多一个批量删除，重扫由同一后台消费者顺序执行。
    pub(super) fn available(&self) -> io::Result<()> {
        if self.closed {
            return Err(io::Error::other("缓存宿主正在关闭"));
        }
        if self.automatic || self.clean.as_ref().is_some_and(|op| op.phase == "cleaning") {
            return Err(io::Error::new(io::ErrorKind::WouldBlock, "正在清理，结束后将自动重扫"));
        }
        Ok(())
    }

    pub(super) fn next_id(&mut self, now: SystemTime) -> io::Result<String> {
        let tick = now.duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
        self.serial = self.serial.checked_add(1).ok_or_else(|| io::Error::other("操作编号溢出"))?;
        // 扫描与清理共享宿主序列，但各自验证查询的操作种类。
        Ok(format!("{:x}-{:x}-{:x}", std::process::id(), tick.as_nanos(), self.serial))
    }

    pub(super) fn fail_automatic_preflight(&mut self, error: &io::Error) {
        let reason = error.to_string();
        let status = &self.auto_status;
        // 启动恢复会周期重试；相同的前置故障保留首次编号，不占用上次实际清理的编号。
        if status.phase == "failed" && status.issue.as_deref() == Some(&reason) && status.scan_id.is_none() && status.clean_id.is_none() {
            return;
        }
        self.auto_status.operation_id = self.next_id(SystemTime::now()).ok();
        self.auto_status.scan_id = None;
        self.auto_status.clean_id = None;
        self.fail_automatic(error);
    }

    pub(super) fn fail_automatic(&mut self, error: &io::Error) {
        // 操作号用于在统一日志中定位整轮失败，不改变已经发布的扫描或清理批次号。
        super::automatic::report(error, self.auto_status.operation_id.as_deref());
        self.auto_status.failed(error.to_string());
    }

    pub(super) fn queue_scan(&mut self, reason: &'static str) -> io::Result<()> {
        let now = SystemTime::now();
        self.id = self.next_id(now)?;
        self.scanned = Some(now);
        self.scan_reason = reason;
        self.phase = "scanning";
        self.processed = 0;
        // 清除上一轮的选择对象，避免客户端在扫描期间误用旧清单。
        self.snapshot = None;
        self.preview = None;
        self.issues.clear();
        self.pending = true;
        Ok(())
    }

    // 当前宿主只保有一份扫描结果，过期请求不会回退到最近的有效结果。
    pub(super) fn require(&self, id: &str) -> io::Result<()> {
        if self.id.is_empty() || self.id != id {
            return Err(io::Error::other(UiIssue::new("CACHE_SCAN_EXPIRED", "缓存操作已过期，请重新扫描")));
        }
        Ok(())
    }

    // 顶层故障使整轮失败；单个来源故障随其他成功条目一并展示。
    pub(super) fn snapshot(&self) -> io::Result<&Arc<Snapshot>> {
        self.snapshot.as_ref().ok_or_else(|| io::Error::other("扫描明细尚未就绪"))
    }

    pub(super) fn publish_auto(&mut self) {
        // 后台轮次只在对应快照已发布后完成，以免页面读到不可分页的预览。
        if self.auto_status.scan_id.as_deref() != Some(self.id.as_str()) {
            return;
        }
        if self.phase == "failed" {
            let reason = self.issues.first().cloned().unwrap_or_else(|| "缓存重扫失败".into());
            self.fail_automatic(&io::Error::other(reason));
        } else if self.phase != "scanning" && self.auto_status.issue.is_none() {
            self.auto_status.phase = "complete";
        }
    }

    pub(super) fn finish(&mut self, result: io::Result<Snapshot>) {
        match result {
            Ok(found) => {
                // 有效数据根已完成枚举，某个来源不能计量也须显示已知小计与遗漏。
                self.phase = if found.issues.is_empty() { "complete" } else { "partial" };
                self.issues = found.issues.clone();
                self.snapshot = Some(Arc::new(found));
            }
            Err(error) => {
                self.phase = "failed";
                self.issues.push(error.to_string());
            }
        }
    }
}
