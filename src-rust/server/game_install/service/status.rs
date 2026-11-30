//! 状态查询即使来源离线也返回已登记的位置；
//! 缺少选项与没有安装不是同一种情况。

use super::{Record, Service, Slot, State, invalid, layout, manifest, registry, task_record};
use crate::server::game_install::container_logs;
use crate::server::resource_updater::game::{InstallRegistration, InstallSource};
use crate::server::{download::object_identity, proton::DownloadJob, task_cache};
use serde::Serialize;
use std::{io, sync::Arc};

// 游戏来源不可修复时仍保留状态对象，
// 避免首页把通信成功误解为可入队。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GameStatus {
    game_id: String,
    options: Option<manifest::Options>,
    installed: Option<Location>,
    job: Option<DownloadJob>,
    pending_location: Option<layout::Paths>,
    maintenance: Option<super::Maintenance>,
    container_logs: Option<container_logs::Location>,
    error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    job_id: String,
    #[serde(flatten)]
    paths: layout::Paths,
    online: bool,
    channel: String,
    quality: String,
    version: String,
}

// 终态从下载中心原有历史投影取回；
// 缓存被清空也不丢失同一个 jobId 和总量。
pub(crate) enum Enqueued {
    Active(Box<DownloadJob>),
    Installed(i64),
}

fn require_game(id: &str) -> io::Result<()> {
    if !manifest::valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "游戏标识无效"));
    }
    Ok(())
}

fn from_install(record: registry::Installed, error: &mut Option<String>) -> io::Result<Location> {
    // 路径每次相对活动根重建；
    // 登记的历史记录不能把界面指回迁移前的备份。
    let paths = layout::paths(record.job_id, &record.folder)?;
    let online = record.online().unwrap_or_else(|e| {
        *error = Some(format!("已登记的游戏目录无法核实：{e}"));
        false
    });
    Ok(Location {
        job_id: record.job_id.to_string(),
        paths,
        online,
        channel: record.channel,
        quality: record.quality,
        version: record.version,
    })
}

// 持锁时取得登记和同一代父任务，
// 释放后才计算路径、碰磁盘或读取日志目录。
struct Known {
    installed: Option<registry::Installed>,
    job: Option<DownloadJob>,
    pending: Option<Arc<Record>>,
    maintenance: Option<super::Maintenance>,
    log_job: Option<i64>,
}

impl Known {
    fn capture(state: &State, game: &str) -> io::Result<Self> {
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let installed = registry::lookup(db, game)?;
        let active = state.game(game).filter(|_| installed.is_none());
        let log_job = match (installed.as_ref(), active) {
            (Some(row), _) => Some(row.job_id),
            (None, Some(slot)) => Some(slot.record.id),
            (None, None) => registry::last_job(db, game)?,
        };
        Ok(Self {
            installed,
            job: active.map(|s| s.snapshot(&state.receipts)).transpose()?,
            pending: active.map(|s| Arc::clone(&s.record)),
            maintenance: state.maintenance.report(game),
            log_job,
        })
    }
}

impl Service {
    fn install_options(&self, game: &str) -> io::Result<manifest::Options> {
        // 先取得资源锁；登记完成后释放任务状态，再校验游戏交付包与索引。
        let disk = InstallRegistration::lock()?;
        let registration = {
            let mut state = self.lock()?;
            InstallRegistration::load(disk, &mut state.receipts, game)?
        };
        manifest::options(InstallSource::from_registration(registration, game)?, game)
    }

    pub(crate) fn status(&self, game: &str) -> io::Result<GameStatus> {
        require_game(game)?;
        let mut error = None;
        let options = self.install_options(game).map_err(|e| error = Some(e.to_string())).ok();
        let Known { installed, job, pending, maintenance, log_job } = Known::capture(&*self.lock()?, game)?;
        // 待安装目标只从父任务冻结的文件夹计算，
        // 不用可编辑名称，也不创建正式目录。
        let pending_location = pending.map(|r| layout::paths(r.id, &r.folder)).transpose()?;
        let container_logs = log_location(log_job, &mut error);
        let installed = installed.map(|r| from_install(r, &mut error)).transpose()?;
        Ok(GameStatus { game_id: game.into(), options, installed, job, pending_location, maintenance, container_logs, error })
    }

    fn existing(state: &State, game: &str, key: (&str, &str)) -> io::Result<Option<Enqueued>> {
        state.require_open()?;
        if state.maintenance.running(game) {
            return Err(io::Error::other("此游戏的维护操作尚未结束"));
        }
        // 重复提交优先返回原任务，不因旧清单已撤下而破坏断点续传。
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        if let Some(done) = registry::lookup(db, game)? {
            return Ok(Some(Enqueued::Installed(done.job_id)));
        }
        let Some(slot) = state.game(game) else {
            return Ok(None);
        };
        let c = &slot.record.selection;
        if key != (&c.channel, &c.quality) {
            return Err(io::Error::other("此游戏已有不同选项的安装任务"));
        }
        Ok(Some(Enqueued::Active(Box::new(slot.snapshot(&state.receipts)?))))
    }

    pub(crate) fn enqueue(&self, game: &str, key: (&str, &str)) -> io::Result<Enqueued> {
        require_game(game)?;
        if let Some(known) = Self::existing(&*self.lock()?, game, key)? {
            return Ok(known);
        }
        let options = self.install_options(game)?;
        let selection = options
            .releases
            .into_iter()
            .find(|c| c.channel == key.0 && c.quality == key.1)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "来源未发布所选渠道和画质"))?;
        let mut state = self.lock()?;
        // 两个窗口可以同时查看相同来源，
        // 但只有落盘前的这次查重授权分配编号。
        if let Some(known) = Self::existing(&state, game, key)? {
            return Ok(known);
        }
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let id = layout::allocate(&self.root, db)?;
        let (_, dir) = task_cache::open_task(&self.root, id)?;
        // 首条父日志不包含下载凭据，
        // 写入返回之前没有任何子文件可派发。
        let record = Record {
            id,
            game_id: game.into(),
            selection,
            folder: options.folder,
            revision: options.revision,
            phase: "queued".into(),
            directory: object_identity(&dir)?,
            first_transfer: None,
            transfer_count: 0,
            snowflake_transfers: false,
            total: None,
            received: 0,
            attempt: None,
            error: None,
            settled: false,
            plan_sha256: None,
        };
        record.validate(id)?;
        if state.active.contains_key(&id) {
            return Err(invalid());
        }
        task_record::save(db, (id, &dir), &record)?;
        crate::logging::business::phase("game_install", (id, Some(game)), ("new", "queued", None));
        let slot = Slot::new(dir, record);
        slot.sample(&state.receipts, true)?;
        let row = slot.public();
        state.maintenance.forget(game);
        state.active.insert(id, slot);
        self.wake.notify_all();
        Ok(Enqueued::Active(Box::new(row)))
    }
}

// 首次安装前没有任务目录。
// 查询日志失败时保留其他安装信息，不伪造“尚无日志”。
fn log_location(id: Option<i64>, error: &mut Option<String>) -> Option<container_logs::Location> {
    id.and_then(|id| container_logs::location(id).map_err(|e| *error = Some(format!("读取容器日志位置失败：{e}"))).ok())
}
