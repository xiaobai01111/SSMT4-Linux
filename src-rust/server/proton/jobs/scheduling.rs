//! 每次退避前交还类别锁，恢复时从持久账本重新领单；关闭信号不需要等待定时器到期。

use super::{Center, Job, publication};
use crate::server::proton::{kind::Kind, legacy, library::Library, registry};
use std::{io, time::Duration};

const FIRST: Duration = Duration::from_millis(120);
const MAXIMUM: Duration = Duration::from_secs(2);

// 类别日志最多有一个未结操作。只有这次重启观察到的发布会延迟启动清理。
struct Publication {
    release: String,
    job: i64,
}

/// 不持宿主状态锁扫描本地库；独立进程持锁不妨碍宿主先启动其他类别的服务。
pub(super) fn try_replay(kind: Kind) -> io::Result<bool> {
    let library = match Library::lock(kind) {
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        result => result?,
    };
    for warning in legacy::replay(&library)? {
        crate::logging::business::recovery(kind.directory(), None, &warning);
    }
    Ok(true)
}

impl Center<'_> {
    fn pending_publication(&self, kind: Kind) -> io::Result<Option<Publication>> {
        let rows = registry::rows(kind)?;
        let Some(row) = rows.into_iter().find(|row| row.state != "installed") else {
            return Ok(None);
        };
        // 迁入、卸载原本由 legacy::replay 完成。若仍有该日志，不能把恢复警告当成功。
        let Some(job) = row.install_job.filter(|_| row.state == "publishing") else {
            return Err(io::Error::other(format!("版本 {} 仍有未结的 {} 操作", row.id, row.state)));
        };
        let original = self.ledger()?.public(job)?;
        if !original.component(kind, &row.id) {
            return Err(io::Error::other(format!("版本 {} 缺少匹配的原发布任务", row.id)));
        }
        let publication = Publication { release: row.id, job };
        // 若不再是可运行的阶段，必须看到落盘终态且意图消失，避免无限等待不存在的工人。
        if matches!(original.phase.as_str(), "publishing" | "verifying" | "extracting") {
            return Ok(Some(publication));
        }
        if self.continue_publication(kind, publication)?.is_some() {
            return Err(io::Error::other("发布意图仍在，但原任务已无法继续对账"));
        }
        Ok(None)
    }

    fn continue_publication(&self, kind: Kind, old: Publication) -> io::Result<Option<Publication>> {
        // 即使 worker 报成功也要核对原意图是否移除，且同一任务确实已有终态历史。
        let row = registry::get_by_id(kind, &old.release)?;
        if row.is_some_and(|row| row.install_job == Some(old.job) && row.state == "publishing") {
            return Ok(Some(old));
        }
        let job = self.ledger()?.public(old.job)?;
        if !job.component(kind, &old.release) {
            return Err(io::Error::other("原发布任务身份已变化"));
        }
        Ok((!matches!(job.phase.as_str(), "complete" | "failed" | "cancelled")).then_some(old))
    }

    fn report_recovery(&self, kind: Kind, checked: io::Result<Option<Publication>>) -> Option<Publication> {
        if self.stopping() {
            return None;
        }
        // 无关的旧目录告警已交常规日志。只报告可核验、仍阻挡此类别恢复的状态。
        match checked {
            Ok(Some(pending)) => return Some(pending),
            Ok(None) => self.cache.component_ready(kind.directory()),
            Err(error) => self.cache.component_failed(kind.directory(), &error),
        }
        None
    }

    fn backoff(&self, delay: &mut Duration) -> io::Result<()> {
        // 普通唤醒不缩短退避；退出和等待使用同一把账本锁，避免关闭信号掉在两个检查之间。
        drop(self.wake.wait_timeout_while(self.ledger()?, *delay, |_| !self.stopping()).map_err(|_| io::Error::other("任务账本锁已失效"))?);
        *delay = (*delay * 2).min(MAXIMUM);
        Ok(())
    }

    fn replay_before_claim(&self, kind: Kind) -> io::Result<()> {
        let mut delay = FIRST;
        while !self.stopping() && !try_replay(kind)? {
            self.backoff(&mut delay)?;
        }
        Ok(())
    }

    pub(super) fn run_worker(&self, kind: Kind, replayed: bool) -> io::Result<()> {
        if !replayed {
            self.replay_before_claim(kind).inspect_err(|error| {
                self.cache.component_failed(kind.directory(), error);
            })?;
        }
        // 等锁的重放也可能因关闭退出。只有该类确实完成了重放才参与启动核对。
        if self.stopping() {
            return Ok(());
        }
        let pending = self.report_recovery(kind, self.pending_publication(kind));
        self.run_queue(kind, pending)
    }

    fn run_queue(&self, kind: Kind, mut pending: Option<Publication>) -> io::Result<()> {
        let mut delay = FIRST;
        while !self.stopping() {
            let outcome = self.next_attempt(kind, pending.is_none());
            // 原发布会由队列正常续作，尝试结束后才读取它的最终回执。
            pending = pending.filter(|_| !self.stopping()).and_then(|old| self.report_recovery(kind, self.continue_publication(kind, old)));
            self.wait_after_attempt((kind, outcome), &mut delay)?;
        }
        Ok(())
    }

    fn wait_after_attempt(&self, (kind, outcome): (Kind, io::Result<bool>), delay: &mut Duration) -> io::Result<()> {
        if let Err(error) = &outcome {
            crate::logging::business::recovery(kind.directory(), None, &error.to_string());
        }
        // 恢复状态下没有可领的任务也要退避，可能原任务刚由独立命令结清。
        if matches!(outcome, Ok(true)) {
            *delay = FIRST;
            return Ok(());
        }
        self.backoff(delay)
    }

    fn next_attempt(&self, kind: Kind, wait: bool) -> io::Result<bool> {
        // 原子文件读取和历史提交都可能短暂失败；重试前先交还类别锁。
        let Some(mut job) = self.claim_slot(kind, wait)? else {
            return Ok(false);
        };
        self.run_locked(&mut job).map_err(|e| io::Error::new(e.kind(), format!("任务 {}：{e}", job.id)))?;
        Ok(true)
    }

    fn run_locked(&self, job: &mut Job) -> io::Result<()> {
        match Library::lock(job.kind) {
            Ok(locked) => self.process_locked(job, &locked),
            // 发布阶段无法取得根时还不能判断是否已经改名；
            // 此时保留归档与意图而不是记失败。
            Err(e) if job.phase == "publishing" || e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) => self.finish_slot(job.id, Err(e)),
        }
    }

    fn process_locked(&self, job: &mut Job, library: &Library) -> io::Result<()> {
        // 排队快照不证明仍拥有这个阶段：争锁期间，独立 local 能以收据完成旧任务。
        if self.ledger()?.state(job.id)?.0 != job.phase {
            return Ok(());
        }
        // 在持类别锁的作用域内完成稳定的控制回执；只把待对账交回无锁退避路径。
        match self.process_slot(job, library) {
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => Err(e),
            Err(e) => self.settle_failure(library, job, e),
            result => self.finish_slot(job.id, result),
        }
    }

    fn settle_failure(&self, library: &Library, job: &Job, error: io::Error) -> io::Result<()> {
        // 操作意图未能安全撤销时保留冻结清单，不能单独写失败而让另一版本重用目标。
        if let Err(abort) = publication::abort_absent(library, &job.release_id, job.id) {
            let reason = format!("{error}；核对发布预留时出错：{abort}");
            return Err(io::Error::new(io::ErrorKind::WouldBlock, reason));
        }
        self.finish_slot(job.id, Err(error))
    }
}
