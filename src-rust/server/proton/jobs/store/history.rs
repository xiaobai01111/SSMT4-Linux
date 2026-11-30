//! 主库永久保留结算回执；
//! 下载中心从独立的可见索引分页，不写链接或待执行命令。

use super::super::Subject;
use super::{DownloadJob, Job, Kind};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::io;

// 单项和分页共用列顺序，避免升级投影时把错误信息读作名称。
macro_rules! select {
    ($from:literal) => {
        concat!(
            "SELECT h.job_id,h.kind,h.release_id,h.phase,h.display_name,h.total_bytes,h.error,
        (SELECT s.received FROM task_stages s WHERE s.job_id=h.job_id AND s.received IS NOT NULL ORDER BY sequence DESC LIMIT 1),",
            $from
        )
    };
}

impl Job {
    // 解析前还没有可信的尺寸和显示名，此时只公开入队标识。
    pub(super) fn display(&self) -> (&str, Option<u64>) {
        match &self.release {
            Some(r) => (super::super::bounded(&r.info.version), Some(r.info.size)),
            None => (&self.release_id, None),
        }
    }
}

const INSERT: &str = "INSERT INTO install_history(job_id,kind,release_id,phase,display_name,total_bytes,error)
    VALUES (?1,?2,?3,?4,?5,?6,?7)";

pub(super) fn insert(conn: &Connection, job: &Job, result: (&str, Option<&str>)) -> rusqlite::Result<()> {
    let (phase, error) = result;
    let (name, size) = job.display();
    // SQLite INTEGER 有符号；拒绝不能无损写入的附件长度。
    let total = size.map(i64::try_from).transpose().map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?;
    let values = params![job.id, job.kind.directory(), job.release_id, phase, name, total, error];
    let inserted = conn.execute(INSERT, values)?;
    if inserted != 1 {
        return Err(rusqlite::Error::QueryReturnedNoRows);
    }
    // 结算旧版遗留的关联任务时，在同一事务中保留已有来源及终态。
    if let Some(failed) = job.retry_of {
        let linked = conn.execute(
            "INSERT INTO component_job_retries(failed_job,retry_job)
            SELECT job_id,?2 FROM install_history WHERE job_id=?1 AND kind=?3 AND release_id=?4 AND phase='failed'",
            params![failed, job.id, job.kind.directory(), job.release_id],
        )?;
        if linked != 1 {
            return Err(rusqlite::Error::QueryReturnedNoRows);
        }
    }
    Ok(())
}

// 资源包使用同一条终态插入，触发器同时更新可见索引与阶段记录。
// 内部附件号不进入历史，清空历史只影响这个父任务的可见性。
pub(in super::super) fn insert_migoto(
    store: &mut super::Store,
    (job, release): (&DownloadJob, &str),
    retire: impl FnOnce(),
) -> io::Result<()> {
    let total = job.total.map(i64::try_from).transpose().map_err(io::Error::other)?;
    let args = params![job.job_id, "migoto", release, job.phase, job.name, total, job.error];
    let change = store
        .db
        .write_transaction(|tx| {
            use crate::server::metadata::history::{Changes, Key};
            let before = Changes::track(tx, Key::Job(job.job_id))?;
            if tx.execute(INSERT, args)? != 1 {
                return Err(rusqlite::Error::QueryReturnedNoRows.into());
            }
            Ok(before.prepare_commit(tx)?)
        })
        .map_err(io::Error::other)?;
    let protection = change.finish(&store.db);
    retire();
    protection
}

// 调用方先验证缓存仍在；仅有历史不能证明用户没有移除本地版本。
pub(in super::super) fn completed_migoto(conn: &Connection, release: &str) -> io::Result<Option<DownloadJob>> {
    const SQL: &str = select!(
        "v.job_id IS NULL FROM install_history h
         LEFT JOIN visible_install_history v ON v.job_id=h.job_id
         WHERE h.kind='migoto' AND h.release_id=?1 AND h.phase='complete' ORDER BY h.job_id DESC LIMIT 1"
    );
    conn.query_row(SQL, [release], projection).optional().map_err(io::Error::other)
}

fn projection(r: &Row<'_>) -> rusqlite::Result<DownloadJob> {
    let (id, kind, release, phase, name, size, error, received, cleared) = r.try_into()?;
    let subject = match kind {
        HistoryKind::Game => Subject::Game(release),
        HistoryKind::Migoto => Subject::Migoto(release),
        HistoryKind::RemoteMod => Subject::RemoteMod(release),
        HistoryKind::Component(kind) => Subject::Component(kind, release),
    };
    // 数据库若出现非法负数，不能将其截断成巨大的无符号字节数。
    let total = decode_size(size)?;
    let mut job = DownloadJob::new((id, subject), phase, (name, total));
    job.received = decode_size(received)?.unwrap_or(0);
    job.error = error;
    job.history_cleared = cleared;
    Ok(job)
}

fn decode_size(total: Option<i64>) -> rusqlite::Result<Option<u64>> {
    total.map(|n| u64::try_from(n).map_err(|_| rusqlite::Error::IntegralValueOutOfRange(5, n))).transpose()
}

pub(super) fn lookup(conn: &Connection, id: i64) -> io::Result<Option<DownloadJob>> {
    const SQL: &str = select!(
        "v.job_id IS NULL FROM install_history h
        LEFT JOIN visible_install_history v ON v.job_id=h.job_id WHERE h.job_id=?1"
    );
    conn.query_row(SQL, [id], projection).optional().map_err(io::Error::other)
}

impl DownloadJob {
    // 游戏父日志最后一次落盘可能失败；
    // 仍在内存槽中的旧日志不能覆盖已清除的回执。
    pub(crate) fn recorded_game(db: &Connection, id: i64, game: &str) -> io::Result<Option<Self>> {
        let receipt = lookup(db, id)?;
        if let Some(row) = &receipt
            && !row.is_game(game)
        {
            return Err(io::Error::other("游戏任务与结算回执的归属不符"));
        }
        Ok(receipt)
    }
}

// 读事务把空页也绑定到确切的清除世代；
// 不能用两条各自自动提交的查询拼接结果。
pub(super) fn page(conn: &mut Connection, cursor: Option<i64>) -> rusqlite::Result<(Vec<DownloadJob>, i64)> {
    let tx = conn.transaction()?;
    let revision =
        tx.query_row("SELECT revision FROM download_history_state WHERE singleton=1", [], crate::server::database::first_column)?;
    let items = visible_page(&tx, cursor)?;
    let committed = tx.commit();
    committed.map(|()| (items, revision))
}

fn visible_page(conn: &Connection, cursor: Option<i64>) -> rusqlite::Result<Vec<DownloadJob>> {
    // CROSS JOIN 固定以可见主键为外层；
    // 即使仅剩一行，也不逐条检查旧回执。
    const SQL: &str = select!(
        "0 FROM visible_install_history v CROSS JOIN install_history h
        ON h.job_id=v.job_id WHERE v.job_id<=?1 ORDER BY v.job_id DESC LIMIT 51"
    );
    let ceiling = cursor.map_or(i64::MAX, |after| after.saturating_sub(1));
    let mut query = conn.prepare(SQL)?;
    query.query_map([ceiling], projection)?.collect()
}

pub(super) use crate::server::game_install::registry::database_floor as high_water;

#[derive(Clone, Copy)]
enum HistoryKind {
    Game,
    Migoto,
    RemoteMod,
    Component(Kind),
}

// 历史查阅也必须拒绝未知类别，不能把它错误导向另一个组件库。
impl rusqlite::types::FromSql for HistoryKind {
    fn column_result(value: rusqlite::types::ValueRef<'_>) -> rusqlite::types::FromSqlResult<Self> {
        // 表驱动映射不宽容新字符串，未知类别仍然是库记录错误。
        const SUBJECTS: &[(&str, HistoryKind)] = &[
            ("game", HistoryKind::Game),
            ("migoto", HistoryKind::Migoto),
            ("remote_mod", HistoryKind::RemoteMod),
            ("proton", HistoryKind::Component(Kind::Proton)),
            ("dxvk", HistoryKind::Component(Kind::Dxvk)),
            ("vkd3d", HistoryKind::Component(Kind::Vkd3d)),
        ];
        let key = value.as_str()?;
        SUBJECTS.iter().find_map(|&(name, kind)| (key == name).then_some(kind)).ok_or(rusqlite::types::FromSqlError::InvalidType)
    }
}
