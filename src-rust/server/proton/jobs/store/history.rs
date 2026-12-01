//! 主库永久保留结算回执；
//! 下载中心从独立的可见索引分页，不写链接或待执行命令。

use super::super::{Subject, launcher_installer};
use super::{DownloadJob, Job, Kind, Store};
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

// SQLite 的字节数为有符号整数，不能截断超出范围的证据。
fn db_size(bytes: u64) -> rusqlite::Result<i64> {
    i64::try_from(bytes).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

pub(super) fn insert(conn: &Connection, job: &Job, result: (&str, Option<&str>)) -> rusqlite::Result<()> {
    let (phase, error) = result;
    let (name, size) = job.display();
    let total = size.map(db_size).transpose()?;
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

// 旧活动项只有与终态的任务号、发布、文件名和大小全部一致才可移除。
fn retire_launcher(conn: &Connection, job: &DownloadJob, release: &str) -> rusqlite::Result<()> {
    let remove = "DELETE FROM download_tasks WHERE job_id=?1 AND kind=?2 AND json_extract(record,'$.id')=?1
        AND json_extract(record,'$.release_id')=?3 AND json_extract(record,'$.filename')=?4
        AND json_extract(record,'$.size')=(SELECT total_bytes FROM install_history WHERE job_id=?1) RETURNING job_id";
    conn.query_row(remove, params![job.job_id, launcher_installer::KIND, release, job.name], |_| Ok(()))?;
    if job.phase != "complete" {
        // 触发器已封存终态；失败和取消用传输器的最后读数，不把早期采样当成最终进度。
        conn.query_row(
            "UPDATE task_stages SET received=?3 WHERE job_id=?1 AND phase=?2 RETURNING sequence",
            params![job.job_id, job.phase, db_size(job.received)?],
            |_| Ok(()),
        )?;
    }
    Ok(())
}

impl Store {
    // 传输已停止；身份交接、可见索引和最后的字节读数须随同一份回执提交。
    pub(in super::super) fn settle_download(&mut self, job: &DownloadJob, retire: impl FnOnce()) -> io::Result<()> {
        use crate::server::metadata::history::{Changes, Key};
        let (kind, release) = match &job.subject {
            Subject::Migoto(release) => ("migoto", release),
            Subject::LauncherInstaller(release) => (launcher_installer::KIND, release),
            _ => return Err(super::changed()),
        };
        let total = job.total.map(db_size).transpose().map_err(io::Error::other)?;
        let args = params![job.job_id, kind, release, job.phase, job.name, total, job.error];
        let change = self
            .db
            .write_transaction(|tx| {
                let before = Changes::track(tx, Key::Job(job.job_id))?;
                if tx.execute(INSERT, args)? != 1 {
                    return Err(rusqlite::Error::QueryReturnedNoRows.into());
                }
                if kind == launcher_installer::KIND {
                    retire_launcher(tx, job, release)?;
                }
                Ok(before.prepare_commit(tx)?)
            })
            .map_err(io::Error::other)?;
        let protection = change.finish(&self.db);
        retire();
        protection
    }

    // 已清除的回执仍可用于复用；文件是否属于这个版本由调用方验证。
    pub(in super::super) fn completed_download(&self, kind: &str, release: &str) -> io::Result<Option<DownloadJob>> {
        const SQL: &str = select!(
            "v.job_id IS NULL FROM install_history h
         LEFT JOIN visible_install_history v ON v.job_id=h.job_id
         WHERE h.kind=?1 AND h.release_id=?2 AND h.phase='complete' ORDER BY h.job_id DESC LIMIT 1"
        );
        let conn = self.db.read_connection().map_err(io::Error::other)?;
        let mut row = conn.query_row(SQL, [kind, release], projection).optional().map_err(io::Error::other)?;
        if let Some(row) = &mut row {
            self.locate_download(row)?;
        }
        Ok(row)
    }

    pub(super) fn locate_download(&self, row: &mut DownloadJob) -> io::Result<()> {
        if matches!(row.subject, Subject::LauncherInstaller(_)) {
            row.destination_path = Some(launcher_installer::destination(&self.root, row.job_id, &row.name)?);
        }
        Ok(())
    }
}

fn projection(r: &Row<'_>) -> rusqlite::Result<DownloadJob> {
    let (id, kind, release, phase, name, size, error, received, cleared) = r.try_into()?;
    let subject = match kind {
        HistoryKind::Game => Subject::Game(release),
        HistoryKind::Migoto => Subject::Migoto(release),
        HistoryKind::RemoteMod => Subject::RemoteMod(release),
        HistoryKind::LauncherInstaller => Subject::LauncherInstaller(release),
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
    LauncherInstaller,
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
            (launcher_installer::KIND, HistoryKind::LauncherInstaller),
            ("proton", HistoryKind::Component(Kind::Proton)),
            ("dxvk", HistoryKind::Component(Kind::Dxvk)),
            ("vkd3d", HistoryKind::Component(Kind::Vkd3d)),
        ];
        let key = value.as_str()?;
        SUBJECTS.iter().find_map(|&(name, kind)| (key == name).then_some(kind)).ok_or(rusqlite::types::FromSqlError::InvalidType)
    }
}
