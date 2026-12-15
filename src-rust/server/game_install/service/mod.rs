//! 单宿主在内存中索引活动父任务；
//! 父记录只在交接时写回，显示快照在同一把锁内限频写入任务目录。

mod cache_scan;
mod control;
mod enqueue;
mod external_update;
mod import;
mod journal;
mod maintenance;
mod processing;
mod retirement;
mod samples;
pub(super) use retirement::prepare_retirement;
pub(super) use samples::{NAME as PROGRESS_FILE, Publication};
mod startup;
mod status;
#[cfg(test)]
mod tests;
mod wizard;
mod worker;

use super::{deploy, installer, layout, manifest, registry, task_record, transfer};
use crate::server::{
    database::{self, Database},
    download::DownloadManager,
    proton::DownloadJob,
    task_cache,
    task_progress::{self, Stage},
};
pub(crate) use cache_scan::{GameRelease, LockedGameRelease, cache_scan};
pub(crate) use control::Control;
pub(crate) use enqueue::Enqueued;
pub(crate) use external_update::{FilePage, check_external_update_idle, check_external_update_relocation};
use journal::{Record, invalid};
pub(crate) use maintenance::{Action, Maintenance};
pub(crate) use status::GameStatus;
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Condvar, Mutex, MutexGuard},
    time::Instant,
};

// 历史库搬运只验证父记录，不打开目录、导入旧日志或启动工人。
pub(in crate::server) fn validate_recovery_parent(id: i64, text: &str) -> io::Result<()> {
    let record: Record = serde_json::from_str(text)?;
    record.validate(id)
}

// 每个活动父号只有一个槽；
// 速度、当前持槽者及退避只属于本轮宿主。
struct Slot {
    record: Arc<Record>,
    dir: Arc<File>,
    received: u64,
    rate: u64,
    disk_rate: u64,
    busy: bool,
    last_sample: Option<Instant>,
    snapshot_file: samples::Destination,
    stages: Vec<Stage>,
    progress: Option<super::progress::InstallProgress>,
    problem: Option<String>,
    // 仅观察向导或重放结算才需要定时唤醒；
    // 等用户确认不占执行槽。
    due: Instant,
}

struct State {
    active: BTreeMap<i64, Slot>,
    maintenance: maintenance::Worklist,
    external_updates: external_update::Worklist,
    receipts: Database,
    closed: bool,
}
pub(crate) struct Service {
    root: PathBuf,
    state: Mutex<State>,
    wake: Condvar,
    startup: startup::Publications,
}

impl Slot {
    fn receipt(&self, db: &Database) -> io::Result<Option<DownloadJob>> {
        let r = &self.record;
        if !matches!(r.phase.as_str(), "publishing" | "complete" | "cancelled" | "failed") {
            return Ok(None);
        }
        // 发布或停止可已提交到 SQLite，
        // 而父日志仍在等最后一次同步。回执优先于旧缓存。
        let mut receipt = DownloadJob::recorded_game(db.read_connection().map_err(io::Error::other)?, r.id, &r.game_id)?;
        if let Some(row) = &mut receipt {
            row.received = if row.phase == "complete" { row.total.unwrap_or(self.received) } else { self.received };
        }
        Ok(receipt)
    }

    fn snapshot(&self, db: &Database) -> io::Result<DownloadJob> {
        Ok(self.receipt(db)?.unwrap_or_else(|| self.public()))
    }

    fn public(&self) -> DownloadJob {
        let r = &self.record;
        let mut row = DownloadJob::game(r.id, r.game_id.clone(), r.folder.clone());
        row.phase.clone_from(&r.phase);
        row.install_progress = self.progress;
        // 解包时独占展示本阶段的写盘计量；缓存复验会给出零写入。
        row.disk_write_bytes_per_second = match self.progress {
            Some(frame) => frame.disk_write_bytes_per_second,
            None if r.phase == "downloading" => Some(self.disk_rate),
            None => None,
        };
        row.processed_entries = self.progress.map(|p| p.entries);
        row.total = r.total;
        row.received = self.received;
        // 队列停止后保留已验证进度，但不能继续显示上一次观测的非零速度。
        if r.phase == "downloading" && self.progress.is_none() && self.rate != 0 {
            row.bytes_per_second = self.rate;
            row.eta_seconds = r.total.map(|n| n.saturating_sub(self.received).div_ceil(self.rate));
        }
        row.error = r.error.as_ref().or(self.problem.as_ref()).cloned();
        row
    }
}

impl State {
    fn new(receipts: Database) -> Self {
        Self { receipts, active: BTreeMap::new(), maintenance: Default::default(), external_updates: Default::default(), closed: false }
    }

    fn require_open(&self) -> io::Result<()> {
        // 关闭与接单在同一把锁内裁决，避免关闭后才写出新的 queued 日志。
        if self.closed {
            return Err(io::Error::other("下载中心正在关闭"));
        }
        Ok(())
    }

    fn game(&self, id: &str) -> Option<&Slot> {
        self.active.values().find(|s| s.record.game_id == id)
    }
    fn slot(&self, id: i64) -> io::Result<&Slot> {
        let value = self.active.get(&id).ok_or_else(invalid)?;
        Ok(value)
    }
    fn editing(&mut self, id: i64) -> io::Result<(&mut Slot, &Database)> {
        Ok((self.active.get_mut(&id).ok_or_else(invalid)?, &self.receipts))
    }
    // 成功历史由发布事务提交；活动槽释放后，独立事务才可以回收成功任务的过程文件。
    fn retire(&mut self, id: i64) -> io::Result<()> {
        let removed = self.active.remove(&id).ok_or_else(invalid)?;
        drop(removed);
        Ok(())
    }
}

impl Service {
    pub(crate) fn for_user(manager: &DownloadManager) -> io::Result<Self> {
        let _layout = crate::server::filesystem::locations::writer_session()?;
        let dirs = crate::server::filesystem::UserDirs::current()?;
        let data = dirs.open_data_dir()?;
        dirs.open_config_dir(&data)?;
        let root = task_cache::root()?;
        let mut state = State::new(database::for_user()?);
        state.maintenance = maintenance::Worklist::restore(&state.receipts)?;
        external_update::restore(state.receipts.read_connection().map_err(io::Error::other)?)?;
        let mut startup = startup::Publications::default();
        for id in task_cache::entries(&root)? {
            if let Some(slot) = Self::restore((&root, &state.receipts), id, |plan| transfer::confirmed(manager, plan))? {
                if state.game(&slot.record.game_id).is_some() {
                    return Err(io::Error::other("同一游戏存在多个未结父任务"));
                }
                startup.capture(&root, &slot);
                crate::logging::business::phase(
                    "game_install",
                    (id, Some(&slot.record.game_id)),
                    ("restored", &slot.record.phase, slot.record.error.as_deref()),
                );
                state.maintenance.forget(&slot.record.game_id);
                state.active.insert(id, slot);
            }
        }
        Ok(Self { root, state: Mutex::new(state), wake: Condvar::new(), startup })
    }

    // 组件和普通下载没有父记录；启动前只导入经过校验的旧游戏任务。
    // 恢复依次核对父库、缓存身份和历史；成功历史不再依赖待回收的日志。
    fn restore(
        (root, db): (&Path, &Database),
        id: i64,
        confirmed: impl FnOnce(&transfer::Frozen) -> io::Result<u64>,
    ) -> io::Result<Option<Slot>> {
        let (_, dir) = task_cache::open_task(root, id)?;
        let conn = db.read_connection().map_err(io::Error::other)?;
        let Some(r) = task_record::restore::<Record>(conn, (id, &dir), |r| r.validate(id))? else {
            return Ok(None);
        };
        if matches!(r.phase.as_str(), "complete" | "cancelled" | "failed") && r.settled {
            if r.phase == "complete" {
                // 历史任务可重放未收完的文件，不重新发出缓存结算信号。
                retirement::recover(root, db, (&dir, &r));
            }
            return Ok(None);
        }
        if Self::published(&r)? {
            // 卸载不删除成功历史，即使旧发布缓存被还原，也只补终态而不重新登记。
            let mut slot = Slot::new(dir, r);
            slot.persist((root, db), |r| {
                r.phase = "complete".into();
                r.settled = true;
            })?;
            retirement::recover(root, db, (&slot.dir, &slot.record));
            // 这是首次补齐父终态，完成回收尝试后再唤醒缓存工作者。
            crate::server::cache_management::settled(crate::server::cache_management::Source::GameInstall);
            return Ok(None);
        }
        Self::restore_active((root, db), Slot::new(dir, r), confirmed)
    }

    // 尚未结算的父任务还须核对冻结计划与本轮恢复阶段。
    // 失败或取消没有后续派工，即使冻结文件已回收也可补交原终态。
    fn restore_active(
        (root, db): (&Path, &Database),
        mut slot: Slot,
        confirmed: impl FnOnce(&transfer::Frozen) -> io::Result<u64>,
    ) -> io::Result<Option<Slot>> {
        if matches!(slot.record.phase.as_str(), "failed" | "cancelled") {
            slot.record.record_stop(&samples::load(&slot.dir, &slot.record).1)?;
            slot.persist((root, db), |r| r.settled = true)?;
            return Ok(None);
        }
        let received = if slot.record.plan_sha256.is_some() {
            let conn = db.read_connection().map_err(io::Error::other)?;
            let (plan, _) = journal::frozen(root, (&slot.dir, &slot.record), conn)?;
            slot.initial_bytes(|| confirmed(&plan))
        } else {
            slot.record.received
        };
        slot.restore_sample(received);
        Ok(Some(slot))
    }

    // 同一事务产生的成功历史优先于缓存；
    // 发布已经完成时，重启只补父记录终态，不再恢复过程派工。
    fn published(record: &Record) -> io::Result<bool> {
        // 仅发布阶段可能处于成功已登记、父头仍来不及结算的断电窗口。
        if record.phase != "publishing" {
            return Ok(false);
        }
        registry::was_completed(record.id, &record.game_id)
    }

    // 锁中逻辑只读写小型记录，大文件验证由固定的后台执行者负责。
    fn lock(&self) -> io::Result<MutexGuard<'_, State>> {
        self.state.lock().map_err(|_| io::Error::other("游戏任务状态锁异常"))
    }

    pub(crate) fn stop(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).closed = true;
        self.wake.notify_all();
    }

    // 已结任务不通过活动表重建；调用者会查同一编号的持久历史。
    pub(crate) fn active_job(&self, id: i64) -> io::Result<Option<DownloadJob>> {
        let state = self.lock()?;
        let Some(slot) = state.active.get(&id) else { return Ok(None) };
        let mut row = slot.snapshot(&state.receipts)?;
        // 升级前的阶段只作为历史前缀。当前字节即使为零也不从历史回填。
        row.stage_history = task_progress::history(&state.receipts, id)?;
        if !row.stage_history.last().is_some_and(Stage::terminal) {
            task_progress::append_active(&mut row.stage_history, &slot.stages);
        }
        Ok(Some(row))
    }

    pub(crate) fn page(&self, after: Option<i64>) -> io::Result<Vec<DownloadJob>> {
        // 与组件相同多取一项判定尾页，游标不依赖任务是否已开始传输。
        use std::ops::Bound::{Excluded, Unbounded};
        let state = self.lock()?;
        let mut items = Vec::new();
        for (_, slot) in state.active.range((Excluded(after.unwrap_or(0)), Unbounded)) {
            if slot.receipt(&state.receipts)?.is_some() {
                continue;
            }
            items.push(slot.public());
            if items.len() == 51 {
                break;
            }
        }
        Ok(items)
    }

    // 比较持锁时的最新阶段；
    // 旧的网络完成、确认页面或解析结果都不能跨越控制屏障。
    fn transition(&self, id: i64, edge: (&str, &str)) -> io::Result<bool> {
        let mut state = self.lock()?;
        let (slot, db) = state.editing(id)?;
        if slot.record.phase != edge.0 {
            return Ok(false);
        }
        slot.persist((&self.root, db), |r| r.phase = edge.1.into())?;
        self.wake.notify_all();
        Ok(true)
    }
}
