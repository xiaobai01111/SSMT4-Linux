//! 活动行与终态共享父编号；终态提交和活动行移除必须在同一个事务内。
//! SQLite 不接触授权；授权只由本轮宿主从排队移交给传输线程。

use super::{Store, history};
use crate::server::{
    database::{DatabaseResult, first_column},
    migoto::{local_mods::ModWorkspace, remote_mods::Provider},
    proton::jobs::{DownloadJob, Subject, remote_mod::RemoteMod},
    task_cache,
    task_progress::Frame,
};
use rusqlite::{Connection, OptionalExtension, Params, Row, Transaction, params};
use std::{
    collections::HashMap,
    io,
    time::{Duration, Instant},
};

// 活动快照、队头和业务键去重共用投影，修改字段时不能漏掉某个入口。
macro_rules! select {
    ($suffix:literal) => {
        concat!("SELECT job_id,game,install_task,workspace,provider,item,file,name,phase FROM remote_mod_jobs", $suffix)
    };
}

// 内存采样可以更频繁；该窗口只限制持久页写入与速率估算。
const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(in super::super) struct Runtime {
    // 授权既不属于任务日志，也不进入公共快照；一旦领单就从这里移出。
    pub(in super::super) grants: HashMap<i64, String>,
    pub(in super::super) progress: Option<Progress>,
    pub(in super::super) unavailable: bool,
}

pub(in super::super) struct Progress {
    pub(in super::super) id: i64,
    pub(in super::super) received: u64,
    pub(in super::super) total: Option<u64>,
    // 取消先提交 SQLite 意图，再在同一把账本锁下更新此位。
    pub(in super::super) cancelled: bool,
    checkpoint: Instant,
    checkpoint_bytes: u64,
    rate: u64,
}

impl Progress {
    // 单个执行槽只保留这一份采样；恢复后没有活跃传输，自然没有速率。
    pub(in super::super) fn new(id: i64) -> Self {
        Self { id, received: 0, total: None, cancelled: false, checkpoint: Instant::now(), checkpoint_bytes: 0, rate: 0 }
    }

    // 历史只采已写入的数据，不能把网络缓存中的字节计进来。
    pub(in super::super) fn update(&mut self, received: u64, total: Option<u64>) -> bool {
        self.received = received;
        self.total = total.or(self.total);
        let now = Instant::now();
        // 累积满一个窗口才用字节差计算速率，避免首包抖动。
        let elapsed = now.duration_since(self.checkpoint);
        if elapsed < SAMPLE_INTERVAL {
            return false;
        }
        self.rate = (received.saturating_sub(self.checkpoint_bytes) as f64 / elapsed.as_secs_f64()) as u64;
        self.checkpoint = now;
        self.checkpoint_bytes = received;
        true
    }

    // 停止或进入发布后，仍展示实写字节，但不显示过时的瞬时速率。
    fn apply(&self, job: &mut DownloadJob) {
        job.received = self.received;
        job.total = self.total;
        if job.phase == "downloading" && self.checkpoint.elapsed() < 2 * SAMPLE_INTERVAL {
            job.bytes_per_second = self.rate;
            job.eta_seconds = self.total.and_then(|total| total.saturating_sub(self.received).checked_div(self.rate));
        }
    }
}

// 行内不含授权，也没有可以重新连接的远端地址。
pub(in super::super) struct Saved {
    pub(in super::super) id: i64,
    pub(in super::super) request: RemoteMod,
    pub(in super::super) phase: String,
}

// 解析稳定键，不用活动资源重新解释已经持久化的来源。
struct ProviderColumn(Provider);

struct WorkspaceColumn(Option<ModWorkspace>);

impl rusqlite::types::FromSql for WorkspaceColumn {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        // 登记表损坏时停止恢复并保留整行。只有已校验的登记表才能确认某个旧键已移除。
        ModWorkspace::lookup(value.as_str()?).map(Self).map_err(|error| rusqlite::types::FromSqlError::Other(Box::new(error)))
    }
}

impl rusqlite::types::FromSql for ProviderColumn {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        Provider::try_from(value.as_str()?.to_owned()).map(Self).map_err(|_| rusqlite::types::FromSqlError::InvalidType)
    }
}

// 旧声明退出后，原键只可用于结算历史，无法再从它取得可写的工作区。
pub(super) enum Recovery {
    Known(Saved),
    Removed { id: i64, phase: String },
}

impl Recovery {
    fn decode_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        let (id, game, task, WorkspaceColumn(workspace), ProviderColumn(provider), item, file, name, phase) = row.try_into()?;
        let Some(workspace) = workspace else { return Ok(Self::Removed { id, phase }) };
        Ok(Self::Known(Saved { id, request: RemoteMod { game, task, workspace, provider, item, file, name }, phase }))
    }
}

impl Saved {
    fn decode_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        match Recovery::decode_row(row)? {
            Recovery::Known(job) => Ok(job),
            Recovery::Removed { .. } => Err(rusqlite::Error::FromSqlConversionFailure(
                3,
                rusqlite::types::Type::Text,
                Box::new(io::Error::other("远程 Mod 任务的原工作区已不在资源声明中。")),
            )),
        }
    }

    pub(in super::super) fn snapshot(self, runtime: &Runtime) -> DownloadJob {
        let (subject, name) = Subject::remote(self.request);
        let mut row = DownloadJob::new((self.id, subject), self.phase, (name, None));
        if let Some(progress) = runtime.progress.as_ref().filter(|p| p.id == self.id) {
            progress.apply(&mut row);
        }
        row
    }
}

impl Store {
    // 按编号查询与控制共用这一读路径，已结算的行从公共历史读取。
    pub(in super::super) fn remote_job(&self, id: i64) -> io::Result<Option<Saved>> {
        find_remote(self.remote_connection()?, select!(" WHERE job_id=?1"), [id])
    }

    pub(in super::super) fn remote_page(&self, cursor: Option<i64>) -> io::Result<Vec<DownloadJob>> {
        let db = self.remote_connection()?;
        // 每类只查下一页所需的行，其他类别会在 Center 合并排序。
        let mut statement = db.prepare(select!(" WHERE job_id>?1 ORDER BY job_id LIMIT 51")).map_err(sql_error("准备远程 Mod 活动分页"))?;
        let rows = statement
            .query_map([cursor.unwrap_or(0)], |row| Saved::decode_row(row).map(|job| job.snapshot(&self.remote)))
            .map_err(sql_error("开始读取远程 Mod 活动分页"))?;
        rows.collect::<rusqlite::Result<_>>().map_err(sql_error("读取远程 Mod 活动项"))
    }

    pub(in super::super) fn enqueue_remote(&mut self, request: RemoteMod, grant: Option<String>) -> io::Result<DownloadJob> {
        let db = self.remote_connection()?;
        // 只对活动任务去重；之前的失败不会阻止用户重新提交新授权。
        if let Some(job) = find_remote(
            db,
            select!(" WHERE (game,install_task,workspace,provider,item,file)=(?1,?2,?3,?4,?5,?6)"),
            params![request.game, request.task, request.workspace.key(), request.provider.id(), request.item, request.file],
        )? {
            return Ok(job.snapshot(&self.remote));
        }
        // 只预留公共编号；附件由提供方持有，不创建普通下载缓存目录。
        let id = task_cache::reserve_range(&self.root, 1, db)?;
        const PHASE: &str = "queued";
        // 排队状态和第一个阶段样本同事务写入，拒绝的请求不会变成活动项。
        self.remote_transaction("提交远程 Mod 入队", |tx| {
            let id = tx.query_row(
                "INSERT INTO remote_mod_jobs VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9) RETURNING job_id",
                params![
                    id,
                    request.game,
                    request.task,
                    request.workspace.key(),
                    request.provider.id(),
                    request.item,
                    request.file,
                    request.name,
                    PHASE
                ],
                first_column::<i64>,
            )?;
            Frame { phase: PHASE, ..Frame::default() }.sample(tx, id, true)?;
            Ok(())
        })?;
        if let Some(grant) = grant {
            self.remote.grants.insert(id, grant);
        }
        Ok(Saved { id, request, phase: PHASE.into() }.snapshot(&self.remote))
    }

    pub(in super::super) fn next_remote(&self) -> io::Result<Option<Saved>> {
        // 正常派工只认已登记且排队中的任务。
        find_remote(self.remote_connection()?, select!(" WHERE phase='queued' ORDER BY job_id LIMIT 1"), [])
    }

    pub(super) fn recover_head(&self) -> io::Result<Option<Recovery>> {
        // 仍按原顺序恢复所有阶段，包括已取消和曾经进入发布屏障的任务。
        let db = self.remote_connection()?;
        db.query_row(select!(" ORDER BY job_id LIMIT 1"), [], Recovery::decode_row)
            .optional()
            .map_err(sql_error("读取待恢复的远程 Mod 任务"))
    }

    pub(in super::super) fn remote_phase(&mut self, id: i64, frame: Frame<'_>) -> io::Result<()> {
        // 查询和控制只见到同一事务提交的阶段与字节，尤其是取消、发布屏障。
        self.remote_transaction("记录远程 Mod 阶段", |tx| {
            tx.query_row(
                "UPDATE remote_mod_jobs SET phase=?2 WHERE job_id=?1 RETURNING job_id",
                params![id, frame.phase],
                first_column::<i64>,
            )?;
            frame.sample(tx, id, true)?;
            Ok(())
        })
    }

    pub(in super::super) fn settle_remote(&mut self, id: i64, terminal: (&str, Option<&str>)) -> io::Result<DownloadJob> {
        let (phase, error) = terminal;
        self.remote_transaction("结算远程 Mod 并移入历史", |tx| {
            // 已完成的字节数来自发布屏障前的实测，不需要重新打开已清理的压缩包。
            let inserted = tx.execute(
                "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes,error)
                 SELECT job_id,'remote_mod',game||':'||install_task||':'||workspace||':'||provider||':'||item||':'||file,?2,name,
                        (SELECT total FROM task_stages WHERE task_stages.job_id=?1 AND total IS NOT NULL ORDER BY sequence DESC LIMIT 1),?3
                 FROM remote_mod_jobs WHERE job_id=?1",
                params![id, phase, error],
            )?;
            if inserted != 1 {
                // 缺行不能提交空历史，调用者须重新核对当前任务状态。
                return Err(rusqlite::Error::QueryReturnedNoRows.into());
            }
            // 终态和活动项都属于这一编号；不能提交只完成一半的交接。
            tx.query_row("DELETE FROM remote_mod_jobs WHERE job_id=?1 RETURNING job_id", [id], |_| Ok(()))?;
            Ok(())
        })?;
        // 结算提交失败时保留授权和进度；只有已提交的终态才放弃它们。
        let unused_grant = self.remote.grants.remove(&id);
        drop(unused_grant);
        if self.remote.progress.as_ref().is_some_and(|p| p.id == id) {
            self.remote.progress = None;
        }
        // 历史索引和终态触发器已提交；回执走与 GET 相同的投影。
        history::lookup(self.connection()?, id)?.ok_or_else(super::changed)
    }

    fn remote_connection(&self) -> io::Result<&Connection> {
        self.db.read_connection().map_err(sql_error("借用远程 Mod 账本连接"))
    }

    fn remote_transaction<T>(&mut self, action: &'static str, write: impl FnOnce(&Transaction<'_>) -> DatabaseResult<T>) -> io::Result<T> {
        self.db.write_transaction(write).map_err(sql_error(action))
    }
}

// 单项查询只把缺行视为不存在，底层读取或解码故障仍通知请求方。
fn find_remote(db: &Connection, sql: &str, args: impl Params) -> io::Result<Option<Saved>> {
    db.query_row(sql, args, Saved::decode_row).optional().map_err(sql_error("读取远程 Mod 任务"))
}

// 错误链保留 SQLite 原因，不把参数、队列授权或 SQL 重新拼入诊断。
fn sql_error<E>(action: &'static str) -> impl FnOnce(E) -> io::Error
where
    E: std::error::Error + Send + Sync + 'static,
{
    move |source| io::Error::other(RemoteSqlFault { action, source: Box::new(source) })
}

#[derive(Debug, thiserror::Error)]
#[error("{action}：{source}")]
struct RemoteSqlFault {
    action: &'static str,
    source: Box<dyn std::error::Error + Send + Sync>,
}
