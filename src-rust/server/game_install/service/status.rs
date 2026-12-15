//! 状态查询即使来源离线也返回已登记的位置；
//! 缺少选项与没有安装不是同一种情况。

use super::{Record, Service, State, layout, manifest, registry};
use crate::server::game_install::prefix_launcher::{self, PrefixLauncher};
use crate::server::game_install::{container_logs, imports};
use crate::server::game_launch::profile::RuntimeMode;
use crate::server::proton::DownloadJob;
use crate::server::resource_updater::game::{InstallRegistration, InstallSource};
use rusqlite::Connection;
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
    imported: Option<imports::ImportStatus>,
    external_update: Option<super::external_update::Summary>,
    repair: Option<super::external_update::repair::Summary>,
    import_channels: Vec<String>,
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
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    entry_in_prefix: bool,
    channel: String,
    quality: String,
    version: String,
    prefix_launcher: Option<PrefixLauncher>,
}

pub(super) fn require_game(id: &str) -> io::Result<()> {
    if !manifest::valid_id(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "游戏标识无效"));
    }
    Ok(())
}

impl Service {
    fn install_location(
        &self,
        record: registry::Installed,
        source: &io::Result<InstallSource>,
        error: &mut Option<String>,
    ) -> io::Result<Location> {
        // 登记的历史记录不能把界面指回迁移前的备份。
        let paths = layout::paths(record.job_id, &record.folder)?;
        let online = reported(record.online(), error, "已登记的游戏目录无法核实：").unwrap_or(false);
        let prefix_launcher = if online { self.find_prefix_launcher(&record, source, error)? } else { None };
        Ok(Location {
            job_id: record.job_id.to_string(),
            paths,
            online,
            entry_in_prefix: record.prefix_entry().is_some(),
            channel: record.channel,
            quality: record.quality,
            version: record.version,
            prefix_launcher,
        })
    }

    fn find_prefix_launcher(
        &self,
        record: &registry::Installed,
        source: &io::Result<InstallSource>,
        error: &mut Option<String>,
    ) -> io::Result<Option<PrefixLauncher>> {
        // 已撤下的来源允许用冻结策略；损坏的来源不能改写已核验的启动器。
        if source.as_ref().is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
            return Ok(None);
        }
        // 收据读取已完成；锁内只借用已迁移连接，不再接触游戏文件。
        let state = self.lock()?;
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        Ok(reported(prefix_launcher::select(db, record, source.as_ref().ok()), error, "").flatten())
    }
}

// 持锁时取得登记和同一代父任务，
// 释放后才计算路径、碰磁盘或读取日志目录。
struct Known {
    installed: Option<registry::Installed>,
    imported: Option<(imports::Binding, RuntimeMode)>,
    external_update: Option<super::external_update::Summary>,
    repair: Option<super::external_update::repair::Summary>,
    activity: Activity,
    maintenance: Option<super::Maintenance>,
}

impl Known {
    fn capture(state: &State, game: &str) -> io::Result<Self> {
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        let installed = registry::lookup(db, game)?;
        let imported = imports::lookup(db, game)?;
        let registered_id = registered_task(installed.as_ref(), imported.as_ref());
        let activity = Activity::capture((state, db), game, registered_id)?;
        let external_update = state.external_updates.summary(db, game, imported.as_ref())?;
        // 捕获配置和登记后再释放锁；离线检查与执行权限探测留到锁外。
        let imported = match imported {
            Some(row) => {
                let mode = row.saved_mode(db, game)?;
                Some((row, mode))
            }
            None => None,
        };
        let repair =
            installed.as_ref().map(|row| super::external_update::repair::summary(db, row, &state.external_updates)).transpose()?.flatten();
        Ok(Self { installed, imported, activity, external_update, repair, maintenance: state.maintenance.report(game) })
    }
}

// 日志优先关联当前正式登记，再关联外部绑定；已结任务只有在没有当前记录时才可见。
fn registered_task(installed: Option<&registry::Installed>, imported: Option<&imports::Binding>) -> Option<i64> {
    match (installed, imported) {
        (Some(row), _) => Some(row.job_id),
        (_, Some(row)) => Some(row.job_id),
        _ => None,
    }
}

// 已受理任务才有待安装路径；日志可独立关联已安装、已导入或已结算的任务。
struct Activity {
    pending: Option<(DownloadJob, Arc<Record>)>,
    log_job: Option<i64>,
}

impl Activity {
    fn capture((state, db): (&State, &Connection), game: &str, registered: Option<i64>) -> io::Result<Self> {
        if registered.is_some() {
            return Ok(Self { pending: None, log_job: registered });
        }
        if let Some(slot) = state.game(game) {
            return Ok(Self { pending: Some((slot.snapshot(&state.receipts)?, Arc::clone(&slot.record))), log_job: Some(slot.record.id) });
        }
        Ok(Self { pending: None, log_job: registry::last_job(db, game)? })
    }

    fn pending_location(self) -> io::Result<Option<(DownloadJob, layout::Paths)>> {
        // 目录名来自父任务冻结记录；读进度不创建正式安装目录。
        self.pending.map(|(job, record)| layout::paths(record.id, &record.folder).map(|paths| (job, paths))).transpose()
    }
}

impl Service {
    pub(super) fn install_source(&self, game: &str) -> io::Result<InstallSource> {
        // 先取得资源锁；登记完成后释放任务状态，再校验游戏交付包与索引。
        let disk = InstallRegistration::lock()?;
        let registration = {
            let mut state = self.lock()?;
            InstallRegistration::load(disk, &mut state.receipts, game)?
        };
        InstallSource::from_registration(registration, game)
    }

    pub(crate) fn status(&self, game: &str) -> io::Result<GameStatus> {
        require_game(game)?;
        let mut error = None;
        let source = self.install_source(game);
        // 先解析发行来源，再采集活动任务；读取来源本身可能需要取得任务状态锁。
        let Known { installed, imported, activity, maintenance, external_update, repair } = Known::capture(&*self.lock()?, game)?;
        let container_logs = log_location(activity.log_job, &mut error);
        let (job, pending_location) = activity.pending_location()?.unzip();
        let installed = installed.map(|record| self.install_location(record, &source, &mut error)).transpose()?;
        let imported = imported.map(|(record, mode)| record.status(mode)).transpose()?;
        let (options, import_channels) = source_options(source, game, &mut error);
        Ok(GameStatus {
            game_id: game.into(),
            options,
            installed,
            imported,
            import_channels,
            external_update,
            repair,
            job,
            pending_location,
            maintenance,
            container_logs,
            error,
        })
    }
}

// 渠道来自已核验键与目录引用，不在状态轮询时读取每份发行目标。
fn source_options(source: io::Result<InstallSource>, game: &str, error: &mut Option<String>) -> (Option<manifest::Options>, Vec<String>) {
    let Some(source) = reported(source, error, "") else {
        return (None, Vec::new());
    };
    let mut channels = source.import_channels().map(str::to_owned).collect::<Vec<_>>();
    let Some(options) = reported(manifest::options(source, game), error, "") else {
        return (None, channels);
    };
    channels.extend(options.releases.iter().map(|release| release.channel.clone()));
    // 没有渠道键才提供空字符串；不使用资源默认渠道代替用户选择。
    if channels.is_empty() {
        channels.push(String::new());
    }
    channels.sort_unstable();
    channels.dedup();
    (Some(options), channels)
}

// 状态投影区分不可用的分项与查询本身失败，保留原始诊断供用户修复。
fn reported<T>(result: io::Result<T>, error: &mut Option<String>, context: &str) -> Option<T> {
    result.map_err(|cause| *error = Some(format!("{context}{cause}"))).ok()
}

// 首次安装前没有任务目录。
// 查询日志失败时保留其他安装信息，不伪造“尚无日志”。
fn log_location(id: Option<i64>, error: &mut Option<String>) -> Option<container_logs::Location> {
    id.and_then(|id| reported(container_logs::location(id), error, "读取容器日志位置失败："))
}
