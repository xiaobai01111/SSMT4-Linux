//! 接单只改变持久状态；游戏锁从确认一直交给共享宿主工人，关窗不取消操作。

mod progress;
pub(super) mod repair;
mod store;
#[cfg(test)]
mod tests;
mod worker;

use super::{Service, State, status::require_game};
use crate::server::{
    database::{self, first_column},
    game_install::{external_update::Change, guard, imports, manifest, registry},
};
use rusqlite::Connection;
use serde::Serialize;
use std::{collections::VecDeque, fs::File, io};

pub(super) use store::restore;

// 检查阶段尚无已核验版本；空版本不代替已装版本，也不授权提前确认。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Summary {
    token: String,
    phase: String,
    quality: String,
    version: String,
    download_bytes: i64,
    added: i64,
    replaced: i64,
    error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error_code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    progress: Option<progress::Progress>,
}

// 一页只包含用户需要确认的路径和类型；预像和原始 URL 永远不经 IPC。
#[derive(Serialize)]
pub(crate) struct FilePage {
    items: Vec<FileItem>,
    total: i64,
}

#[derive(Serialize)]
struct FileItem {
    path: String,
    kind: &'static str,
}

// 替换的类型来自扫描证据，客户端不能提交或改变它。
impl From<Change> for FileItem {
    fn from(change: Change) -> Self {
        let kind = if change.is_replacement() { "replace" } else { "add" };
        Self { path: change.path, kind }
    }
}

// 已应答的操作直到持久结算都持有游戏锁；从客户端移动到工人不会留下空档。
struct Work {
    game: String,
    binding: Box<imports::Binding>,
    token: String,
    action: Action,
    _lease: File,
}

// Apply 不携带新的质量或发布版本，只执行已持久确认的令牌。
enum Action {
    Check(String),
    Apply,
}

// 工人只自动回收原有私有介质，不根据数据库找出外部路径再写一次。
#[derive(Default)]
pub(super) struct Worklist {
    pending: VecDeque<Pending>,
    cleanup: bool,
    // 全部更新共用一个执行工人，队列里尚未开始的游戏没有进度样本。
    live: Option<(String, progress::Progress)>,
    live_repair: Option<(String, std::sync::Arc<std::sync::atomic::AtomicBool>)>,
}

enum Pending {
    Update(Work),
    Repair(repair::Work),
}

fn stale() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "外部游戏绑定或检查令牌已变化，请刷新后重试")
}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "该游戏渠道或发布形式不能原地更新，请使用发行商的更新方式")
}

// 已开始的发布失败后，文件锁会释放；磁盘回执仍阻止启动和修改绑定，直到原计划得到验证。
pub(crate) fn check_external_update_idle(db: &Connection, game: &str) -> io::Result<()> {
    let sql = "SELECT EXISTS(SELECT 1 FROM game_directory_updates WHERE game_id=?1 AND current=1
        AND (phase='applying' OR (phase='interrupted' AND publishing=1)))";
    if db.query_row(sql, [game], first_column).map_err(io::Error::other)? {
        return Err(guard::busy());
    }
    Ok(())
}

pub(crate) fn check_external_update_relocation(db: &Connection) -> io::Result<()> {
    // 目录迁移先于库升级；旧版本没有冻结外部计划，也不因搬家而创建新库。
    if database::verify_history(db).map_err(io::Error::other)? < 3 {
        return Ok(());
    }
    let sql = "SELECT EXISTS(SELECT 1 FROM game_directory_updates WHERE current=1
        AND phase IN ('checking','ready','applying','interrupted'))";
    if db.query_row(sql, [], first_column).map_err(io::Error::other)? {
        return Err(io::Error::other("存在尚未结算的外部游戏更新，不能移动活动目录"));
    }
    Ok(())
}

impl Worklist {
    pub(super) fn summary(&self, db: &Connection, game: &str, binding: Option<&imports::Binding>) -> io::Result<Option<Summary>> {
        let Some(binding) = binding.filter(|binding| !binding.associated()) else { return Ok(None) };
        let mut summary = store::summary(db, (game, binding.job_id))?;
        if let Some(current) = &mut summary {
            self.attach_progress(current);
        }
        Ok(summary)
    }
}

fn resolve(db: &Connection, (game, job): (&str, i64)) -> io::Result<imports::Binding> {
    // 有正式收据或要交给发行商启动器的正文，都不是这里可写的独立导入。
    if registry::lookup(db, game)?.is_some() {
        return Err(unsupported());
    }
    let binding = imports::lookup(db, game)?.filter(|b| b.job_id == job).ok_or_else(stale)?;
    if binding.associated() || binding.launcher.is_some() {
        return Err(unsupported());
    }
    Ok(binding)
}

// 接口复用宿主的同一任务账本，不给导入更新额外生成一个可控下载任务。
impl Service {
    pub(crate) fn check_game_directory_update(&self, target: (&str, i64), quality: &str) -> io::Result<()> {
        if !manifest::valid_choice(quality) {
            return Err(stale());
        }
        self.submit_external_update(target, |db| {
            check_external_update_idle(db.read_connection().map_err(io::Error::other)?, target.0)?;
            let token = uuid::Uuid::new_v4().simple().to_string();
            store::begin(db, target, (&token, quality))?;
            Ok((token, Action::Check(quality.into())))
        })
    }

    pub(crate) fn apply_game_directory_update(&self, target: (&str, i64), token: &str) -> io::Result<()> {
        self.submit_external_update(target, |db| {
            store::authorize(db.read_connection().map_err(io::Error::other)?, target, token)?;
            Ok((token.into(), Action::Apply))
        })
    }

    fn submit_external_update(
        &self,
        (game, job): (&str, i64),
        record: impl FnOnce(&mut database::Database) -> io::Result<(String, Action)>,
    ) -> io::Result<()> {
        require_game(game)?;
        // 接单前固定这代导入的游戏锁，落库成功后才把锁和任务一并交给工人。
        let lease = guard::game(game)?;
        let binding = self.lock()?.update_binding((game, job))?;
        // 外盘核验可阻塞；只有该游戏的租约跨过磁盘查询。
        binding.update_root()?;
        let mut state = self.lock()?;
        if state.update_binding((game, job))? != binding {
            return Err(stale());
        }
        let (token, action) = record(&mut state.receipts)?;
        // 状态与队列在同一把锁下交接；任何读者都不会错过已持久化的工作。
        let work = Work { game: game.into(), binding: Box::new(binding), token, action, _lease: lease };
        state.external_updates.pending.push_back(Pending::Update(work));
        self.wake.notify_all();
        Ok(())
    }

    // 离线仍可查看原检查清单；仅执行者重新确认当前源目录。
    pub(crate) fn game_directory_update_files(&self, target: (&str, i64), token: &str, offset: u32) -> io::Result<FilePage> {
        require_game(target.0)?;
        let state = self.lock()?;
        let db = state.receipts.read_connection().map_err(io::Error::other)?;
        resolve(db, target)?;
        let summary = store::summary(db, target)?.filter(|s| s.token == token).ok_or_else(stale)?;
        store::page(db, summary, offset)
    }

    // 撤销或更正入口后，工人回收的只是原冻结缓存，不跟随映射触及外部根。
    // 和普通工人一起唤醒，不让多个窗口分别驱动同一个缓存任务。
    pub(super) fn queue_update_retirement(&self, state: &mut State) {
        state.external_updates.cleanup = true;
        self.wake.notify_all();
    }
}

// 安装排队早于游戏锁；同时检查未结算槽，不能让两条写流程抢同一游戏。
impl State {
    fn update_binding(&self, (game, job): (&str, i64)) -> io::Result<imports::Binding> {
        self.require_open()?;
        if self.game(game).is_some() || self.maintenance.running(game) {
            return Err(guard::busy());
        }
        resolve(self.receipts.read_connection().map_err(io::Error::other)?, (game, job))
    }
}
