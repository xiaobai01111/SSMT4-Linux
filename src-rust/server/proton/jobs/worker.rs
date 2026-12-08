//! 每类只有一个可回收的工人。
//! 窗口连接既不占用库锁，也不决定安装的寿命。

use super::{Center, Job, Store, acquisition::Package};
use crate::server::proton::{catalog, install::Work, kind::Kind, library::Library, sources};
use crate::server::{download::TaskId, game_install::progress::InstallProgress};
use std::{fs::File, io, sync::atomic::Ordering};

#[derive(Default, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Extraction {
    pub entries: u64,
    written_bytes: Option<u64>,
    pub disk_write_bytes_per_second: Option<u64>,
}

// 外部解包器只有条目与内核写盘量；
// 内部摘要扫描另有准确的输入字节总量。
#[derive(Clone, Copy)]
pub(super) enum LocalProgress {
    Checking(InstallProgress),
    Extracting(Extraction),
}

impl Job {
    /// 老宿主冻结任务时还没有来源标识。
    /// 仅靠离线信息补齐，拒绝已知源码后才允许请求包体。
    fn require_binary(&mut self) -> io::Result<()> {
        let Some(release) = &mut self.release else {
            return Ok(());
        };
        let info = &mut release.info;
        if info.family_id.is_none() {
            info.family_id = catalog::family_id(self.kind, &info.id);
        }
        if let Some(id) = info.family_id.as_deref()
            && let Some(installable) = catalog::source_policy(self.kind, id)?
        {
            return sources::require_binary(installable);
        }
        Ok(())
    }

    /// 新任务首次解析与重启重装不同：安装阶段不可再从远端补齐缺失字段。
    fn saved_package<'a>(&'a self, library: &'a Library) -> io::Result<(Package<'a>, Work<'a>)> {
        let release = self.release.as_ref().ok_or_else(|| io::Error::other("缺少已冻结的安装信息"))?;
        let package = Package { library, release };
        let work = self.saved_work(&package)?;
        Ok((package, work))
    }
}

impl Center<'_> {
    // 唤醒只是提示，需在账本锁内重新检查退出标志和可运行项。
    pub(super) fn claim_slot(&self, kind: Kind, wait: bool) -> io::Result<Option<Job>> {
        let mut store = self.ledger()?;
        while !self.stopping() {
            if let Some(mut job) = store.next(kind)? {
                start_queued(&mut store, &mut job)?;
                return Ok(Some(job));
            }
            // 恢复中的旧发布可能由独立 CLI 结清，此时周期性核对终态不能等待新任务唤醒。
            if !wait {
                return Ok(None);
            }
            store = self.wake.wait(store).map_err(|_| io::Error::other("任务账本锁已失效"))?;
        }
        Ok(None)
    }

    pub(super) fn stopping(&self) -> bool {
        self.closing.load(Ordering::Acquire)
    }

    /// 耗时解析、校验缓存和轮询传输后均需重新参加裁决，旧快照不能授权下一步。
    pub(super) fn may_download(&self, store: &mut Store, id: i64) -> io::Result<bool> {
        Ok(!self.stopping() && store.state(id)?.0 == "downloading")
    }

    pub(super) fn process_slot(&self, job: &mut Job, library: &Library) -> io::Result<()> {
        if matches!(job.phase.as_str(), "pausing" | "cancelling") {
            return Ok(());
        }
        // 强杀可能只丢了完成登记。先同步同一任务的最终收据，不依赖归档仍然存在。
        if library.published(&job.release_id, job.id)? {
            return Ok(());
        }
        // 已改名的版本只对账；未发布的冻结版本仍须经过当前本地来源政策与包内容校验。
        job.require_binary()?;
        if job.phase != "downloading" {
            return self.restore_install(job, library);
        }
        let Some(release) = self.release_for(job)? else {
            return Ok(());
        };
        self.obtain_install(job, &Package { library, release: &release })
    }

    fn release_for(&self, job: &mut Job) -> io::Result<Option<catalog::Release>> {
        // 冻结的信息随任务而不是远程目录的有效期保留，暂停后无需重新选包。
        if let Some(release) = job.release.take() {
            return Ok(Some(release));
        }
        let resolve = || catalog::resolve(job.kind, &job.release_id);
        let started = std::time::Instant::now();
        let first = resolve();
        if !first.as_ref().is_err_and(|error| sources::temporary(error).is_some()) {
            return self.settle_release(job.id, first, 0);
        }
        // 短暂断线给一次重查机会；等待不持父账本锁，停止意图阻止第二次请求。
        if let Err(error) = first {
            let mut event = crate::logging::Event::new(
                crate::logging::Level::Warning,
                (job.kind.directory(), "metadata_retry"),
                "版本信息请求失败，准备重查",
            )
            .with_task(job.id)
            .with_error("METADATA_RETRY", &error)
            .elapsed_since(started);
            event.phase = Some("resolving".into());
            event.retry_count = Some(0);
            event.wait_ms = Some(250);
            event.record();
        }
        std::thread::sleep(std::time::Duration::from_millis(250));
        if !self.may_download(&mut *self.ledger()?, job.id)? {
            return Ok(None);
        }
        self.settle_release(job.id, resolve(), 1)
    }

    fn settle_release(&self, id: i64, resolved: io::Result<catalog::Release>, retries: u8) -> io::Result<Option<catalog::Release>> {
        let mut store = self.ledger()?;
        if store.state(id)?.0 != "downloading" {
            return Ok(None);
        }
        // 最后一次请求耗尽时即使正关闭宿主也要保存暂停，不能下次启动又请求详情。
        match resolved {
            Err(error) => {
                let Some(cause) = sources::temporary(&error) else {
                    return Err(error);
                };
                store.pause_network(id, format!("版本信息：{cause}（已重试 {retries} 次），已暂停"))?;
                Ok(None)
            }
            Ok(_) if self.stopping() => Ok(None),
            Ok(release) => store.freeze(id, release).map(Some),
        }
    }

    // 得到归档不等于可以安装；
    // 最后一次下载控制与 begin_install 争用同一把锁。
    fn obtain_install(&self, job: &Job, package: &Package<'_>) -> io::Result<()> {
        let Some((work, source)) = self.acquire(job, package)? else {
            return Ok(());
        };
        let Some(proof) = self.await_archive(job.id, source)? else {
            return Ok(());
        };
        if !self.begin_install(job.id)? {
            return Ok(());
        }
        let archive = self.check_package(job.id, (&work, package.release), proof.0)?;
        self.install_archive(job.id, package, (work, archive))
    }

    fn begin_install(&self, id: i64) -> io::Result<bool> {
        // 从此刻起不再接受用户控制；
        // 归档发布完成本身绝不意味着安装成功。
        let mut store = self.ledger()?;
        if !self.may_download(&mut store, id)? {
            return Ok(false);
        }
        store.phase(id, "verifying")?;
        Ok(true)
    }

    // 安装恢复使用冻结的清单，不重新选择上游的“最新版本”。
    fn restore_install(&self, job: &Job, library: &Library) -> io::Result<()> {
        let (package, work) = job.saved_package(library)?;
        // 重启后不信任内存中的传输证明；
        // 归档丢失、摘要不符均不得重新联网或覆盖版本。
        self.ledger()?.phase(job.id, "verifying")?;
        let archive = self.check_package(job.id, (&work, package.release), None)?;
        self.install_archive(job.id, &package, (work, archive))
    }

    fn check_package(&self, id: i64, (work, release): (&Work<'_>, &catalog::Release), fresh: Option<TaskId>) -> io::Result<File> {
        let checked = work.verified(
            release,
            (fresh.map(|task| (self.manager, task)), &|value| {
                self.progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, LocalProgress::Checking(value));
                if let Err(e) = self.record_check(id, value) {
                    crate::logging::business::recovery("download", Some(id), &e.to_string());
                }
            }),
        );
        // 结束后只保留阶段历史，下一次查询不得把旧速率当成实时数据。
        self.clear_progress(id);
        checked
    }

    fn clear_progress(&self, id: i64) {
        let mut progress = self.progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let _previous = progress.remove(&id);
    }

    fn record_check(&self, id: i64, value: InstallProgress) -> io::Result<()> {
        let frame =
            crate::server::task_progress::Frame { phase: "verifying", progress: Some(serde_json::to_value(value)?), ..Default::default() };
        self.ledger()?.sample(id, frame, value.boundary)
    }

    fn install_archive(&self, id: i64, package: &Package<'_>, verified: (Work<'_>, File)) -> io::Result<()> {
        let (work, archive) = verified;
        let stage = self.extract_job(id, &work, archive)?;
        package.library.publish(&stage, package.release, id)
    }

    // 同步更新内存计数与持久样本，任何查询失败都不会阻塞外部解包器排空管道。
    fn progress_entries(&self, id: i64, sample: Extraction) {
        if let Err(e) = self.record_entries(id, sample, false) {
            crate::logging::business::recovery("download", Some(id), &e.to_string());
        }
        self.progress.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(id, LocalProgress::Extracting(sample));
    }

    fn record_entries(&self, id: i64, sample: Extraction, force: bool) -> io::Result<()> {
        let frame = crate::server::task_progress::Frame {
            phase: "extracting",
            stage: "extracting",
            progress: Some(serde_json::to_value(sample)?),
            ..Default::default()
        };
        self.ledger()?.sample(id, frame, force)
    }

    fn extract_job<'w>(&self, id: i64, work: &'w Work<'_>, archive: File) -> io::Result<crate::server::proton::stage::Stage<'w>> {
        self.ledger()?.phase(id, "extracting")?;
        // 轮询读内存快照；后台按秒保存进度，关闭窗口不影响记录。
        let result = self.extract_counted(id, work, archive);
        // 先退出解包阶段再归还计数。
        // 失败路径也不把这个 jobId 留在内存里。
        if result.is_ok() {
            self.ledger()?.phase(id, "publishing")?;
        }
        self.clear_progress(id);
        result
    }

    fn extract_counted<'w>(&self, id: i64, work: &'w Work<'_>, archive: File) -> io::Result<crate::server::proton::stage::Stage<'w>> {
        let mut latest = Extraction::default();
        let mut disk = crate::server::download::Meter::new(std::time::Instant::now());
        self.progress_entries(id, latest);
        let extracted = work.extract(archive, &mut |entries, written| {
            // 子进程从零开始，末帧可能只有条目数更新，不能再次计算相同的写入量。
            let delta = written.map(|n| n.saturating_sub(latest.written_bytes.unwrap_or(0)));
            let rate = delta.map(|n| disk.network_rate(std::time::Instant::now(), n));
            latest = Extraction { entries, written_bytes: written, disk_write_bytes_per_second: rate };
            self.progress_entries(id, latest);
        });
        self.record_entries(id, latest, true)?;
        extracted
    }
}

fn start_queued(store: &mut Store, job: &mut Job) -> io::Result<()> {
    // 取得名额和写入下载阶段是同一个裁决，暂停不会误走队列快捷路径。
    if job.phase == "queued" {
        store.phase(job.id, "downloading")?;
        job.phase = "downloading".into();
    }
    Ok(())
}
