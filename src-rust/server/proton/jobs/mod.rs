//! 每类只有一个执行者；窗口只读取宿主快照。网络、哈希和解包都不持有状态锁。

mod acquisition;
mod control;
mod games;
mod launcher_installer;
mod migoto;
pub(super) mod publication;
mod remote_mod;
pub(super) use remote_mod::RemoteMod;
pub(crate) use store::{cache_release, cache_scan};
pub(super) use store::{complete_publication, require_publication};
mod snapshot;
pub(crate) use snapshot::DownloadJob;
use snapshot::Subject;
mod store;
mod transfer;
pub(super) use control::Control;
mod scheduling;
mod worker;
mod workspace;

use super::{kind::Kind, model::Release};
use crate::server::download::{DownloadManager, TaskId};
use crate::server::game_install::service::Service;
use serde::Serialize;
use std::{
    collections::HashMap,
    io,
    sync::{
        Condvar, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};
use store::Store;

const KINDS: [Kind; 3] = [Kind::Proton, Kind::Dxvk, Kind::Vkd3d];

// 执行器独占每类的槽，只有它需要工作路径与未公开的附件信息。
#[derive(Serialize, serde::Deserialize)]
struct Job {
    id: i64,
    kind: Kind,
    release_id: String,
    phase: String,
    release: Option<Release>,
    #[serde(skip)]
    binding: Option<workspace::Binding>,
    work_name: Option<String>,
    // 网络暂停和失败都携带业务原因；前者仍留在活动账本，不写安装历史。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    // 兼容旧版已接单的任务，结算时仍能关联当时的失败回执。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retry_of: Option<i64>,
}

// 直接序列化到帧，空游标和缺省世代都无需分配临时字符串。
#[derive(Serialize)]
struct Decimal(#[serde(serialize_with = "snapshot::decimal")] i64);

// 只有存在下一页时返回游标，最后一页即使恰有五十条也返回 null。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Page {
    items: Vec<DownloadJob>,
    next_cursor: Option<Decimal>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_revision: Option<Decimal>,
}

/// 服务生命周期覆盖所有窗口。停止标志和条件变量共享账本锁，避免丢失唤醒。
pub(super) struct Center<'a> {
    pub(super) cache: crate::server::cache_management::Host,
    manager: &'a DownloadManager,
    pub(super) games: Service,
    store: Mutex<Store>,
    closing: AtomicBool,
    wake: Condvar,
    progress: Mutex<HashMap<i64, worker::LocalProgress>>,
    replayed: [bool; 3],
}

/// 截断到有效 UTF-8 边界，单个诊断或上游名称不会耗尽协议帧。
pub(super) fn bounded(s: &str) -> &str {
    &s[..s.floor_char_boundary(2048)]
}

impl<'a> Center<'a> {
    pub(super) fn attach(manager: &'a DownloadManager) -> io::Result<Self> {
        // 启动重放不能持任务账本锁。遭遇独立 CLI 持锁时，
        // 交给相应 worker 延迟到领单前完成。
        let mut replayed = [false; 3];
        for (ready, kind) in replayed.iter_mut().zip(KINDS) {
            *ready = scheduling::try_replay(kind)?;
        }
        let mut store = Store::for_user()?;
        store.recover_remote_mods(remote_mod::INTERRUPTED)?;
        Ok(Self {
            manager,
            cache: crate::server::cache_management::Host::configured(),
            games: Service::for_user()?,
            replayed,
            store: Mutex::new(store),
            closing: AtomicBool::new(false),
            wake: Condvar::new(),
            progress: Mutex::default(),
        })
    }

    // 锁异常不能当作空账本，否则接单方可能重复提交已有意图。
    fn ledger(&self) -> io::Result<MutexGuard<'_, Store>> {
        self.store.lock().map_err(|_| io::Error::other("任务账本状态锁异常"))
    }

    fn component_worker(&self, index: usize) -> impl FnOnce() -> io::Result<()> + '_ {
        move || self.run_worker(KINDS[index], self.replayed[index])
    }

    // 这些执行槽不参与兼容层类别锁；向导等待、缓存清理和资源包下载互不阻塞。
    // 游戏工作组独立领取任务；所有工人共用同一传输配额。
    fn business_workers<'s, 'env>(&'s self, scope: &'s thread::Scope<'s, 'env>) -> [thread::ScopedJoinHandle<'s, io::Result<()>>; 3] {
        [
            scope.spawn(|| self.run_migoto()),
            scope.spawn(|| self.run_remote_mods()),
            scope.spawn(|| self.cache.work(self.manager, &self.games)),
        ]
    }

    pub(super) fn serve<T>(&self, run: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        thread::scope(|scope| {
            // 线程数只依赖组件类别，与连接数或队列长度无关。
            let workers = std::array::from_fn::<_, 3, _>(|i| scope.spawn(self.component_worker(i)));
            let business = self.business_workers(scope);
            let games = self.game_workers(scope);
            // 回调停止接单并唤醒空闲线程；这里等待所有不可取消的安装发布。
            let result = run();
            workers.into_iter().chain(business).chain(games).try_for_each(join_worker)?;
            result
        })
    }

    pub(super) fn stop_accepting(&self) {
        self.cache.stop();
        let _ledger = self.store.lock().unwrap_or_else(|e| e.into_inner());
        self.closing.store(true, Ordering::Release);
        self.wake.notify_all();
        self.games.stop();
    }

    fn accepting(&self) -> io::Result<()> {
        if self.stopping() {
            return Err(io::Error::other("下载中心正在关闭"));
        }
        Ok(())
    }

    pub(super) fn enqueue(&self, kind: Kind, release: &str) -> io::Result<DownloadJob> {
        if !super::catalog::valid_id(release) {
            return Err(io::Error::other("版本标识无效"));
        }
        let mut store = self.ledger()?;
        self.accepting()?;
        let id = store.enqueue(kind, release)?;
        self.wake.notify_all();
        self.snapshot(store.public(id)?)
    }

    pub(super) fn lookup(&self, id: i64) -> io::Result<DownloadJob> {
        // 活动记录各自维护；封存后都从同一历史表读取。
        let mut row = match self.games.active_job(id)? {
            Some(game) => game,
            None => self.other_job(id)?,
        };
        self.ledger()?.history(&mut row)?;
        Ok(row)
    }

    fn other_job(&self, id: i64) -> io::Result<DownloadJob> {
        let mut store = self.ledger()?;
        if let Some(row) = store.launcher_job(self.manager, id)? {
            return Ok(row);
        }
        if let Some(row) = store.remote_job(id)? {
            return Ok(row.snapshot(&store.remote));
        }
        if let Some(row) = self.migoto_job(&mut store, id)? {
            return Ok(row);
        }
        self.snapshot(store.public(id)?)
    }

    pub(super) fn clear_history(&self) -> io::Result<()> {
        let mut store = self.ledger()?;
        self.accepting()?;
        store.sync_launchers(self.manager)?;
        store.clear_history()
    }

    // 投影与传输计量分开读取；任务历史不再依赖临时归档仍然存在。
    pub(super) fn list(&self, history: bool, cursor: Option<i64>) -> io::Result<Page> {
        let mut store = self.ledger()?;
        let (mut items, history_revision) = if history {
            store.sync_launchers(self.manager)?;
            let (items, revision) = store.history_page(cursor)?;
            (items, Some(Decimal(revision)))
        } else {
            let launchers = store.active_launchers(self.manager, cursor)?;
            let mut items = store.active_page(cursor)?;
            items.extend(launchers);
            // 各来源最多取游标后的 51 项；合并排序之后才裁切公共的一页。
            items.extend(self.migoto_page(&mut store, cursor)?);
            items.extend(store.remote_page(cursor)?);
            // 游戏页有自己的锁，读取它之前先归还共享账本。
            drop(store);
            items.extend(self.games.page(cursor)?);
            items.sort_unstable_by_key(|item| item.job_id);
            (items, None)
        };
        let next_cursor = (items.len() > 50).then(|| Decimal(items[49].job_id));
        items.truncate(50);
        for item in &mut items {
            self.measure(item)?;
        }
        Ok(Page { items, next_cursor, history_revision })
    }

    fn snapshot(&self, mut job: DownloadJob) -> io::Result<DownloadJob> {
        self.measure(&mut job)?;
        Ok(job)
    }

    fn measure(&self, job: &mut DownloadJob) -> io::Result<()> {
        // 只使用已写入的有效字节；错误不能伪装为零速率、零进度的成功查询。
        if let Some(id) = job.task {
            let task = self.manager.snapshot(id).map_err(io::Error::other)?;
            job.received = task.confirmed_bytes.max(task.staged_bytes);
            job.total = job.total.or(task.total);
            if job.phase == "downloading" {
                job.bytes_per_second = task.bytes_per_second;
                job.disk_write_bytes_per_second = Some(task.disk_write_bytes_per_second);
            }
            job.eta_seconds = job.total.and(task.eta).map(|eta| eta.as_secs());
        }
        if matches!(job.phase.as_str(), "verifying" | "extracting" | "publishing" | "complete") {
            job.received = job.total.unwrap_or(job.received);
            job.eta_seconds = None;
        }
        // 每次读取计数与进度互相独立，不需要访问已解开的文件树。
        if job.install_progress.is_none() && matches!(job.phase.as_str(), "extracting" | "verifying") {
            self.local_progress(job)?;
        }
        Ok(())
    }

    fn local_progress(&self, job: &mut DownloadJob) -> io::Result<()> {
        let progress = self.progress.lock().map_err(|_| io::Error::other("解压计数状态锁异常"))?;
        // 过期的采样类型不能盖过已经发布的新阶段。
        let sample = progress.get(&job.job_id);
        match (job.phase.as_str(), sample) {
            ("verifying", Some(worker::LocalProgress::Checking(value))) => {
                job.install_progress = Some(*value);
                job.disk_write_bytes_per_second = Some(0);
            }
            ("extracting", Some(worker::LocalProgress::Extracting(sample))) => {
                job.processed_entries = Some(sample.entries);
                job.disk_write_bytes_per_second = sample.disk_write_bytes_per_second;
            }
            _ => (),
        }
        Ok(())
    }
}

// join 同时传播 panic 和执行器的持久化错误，不能把异常停机报告为正常退出。
// 到这里才允许释放对同一个 DownloadManager 的借用。
fn join_worker(worker: thread::ScopedJoinHandle<'_, io::Result<()>>) -> io::Result<()> {
    worker.join().map_err(|_| io::Error::other("下载中心执行线程异常退出"))?
}
