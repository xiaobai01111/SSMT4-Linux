//! 先提交业务事务再释放意图。两个存储之间中断时，下一位持锁者只结清同一快照。

use super::{Kind, Row, conflict, database, journal::Journal, lookup, recovery, registered};
use crate::server::{
    database::{Database, DatabaseResult},
    metadata,
    proton::jobs,
};
use rusqlite::{Connection, params};
use std::io;

pub(super) fn install(tx: &Connection, kind: Kind, row: &Row) -> DatabaseResult<()> {
    // 唯一键冲突不等于幂等；必须身份证据、路径和整份持久字段都相同。
    if registered(tx, kind, row)? {
        return Ok(());
    }
    let sql = "INSERT INTO managed_installations(kind,release_id,family_id,family_name,version,arch,
        family_dir,version_dir,install_job,package_type,receipt_defaults) VALUES (?,?,?,?,?,?,?,?,?,?,?)";
    let count = tx.execute(
        sql,
        params![
            kind.directory(),
            row.id,
            row.family_id,
            row.family_name,
            row.version,
            row.arch,
            row.family_dir,
            row.version_dir,
            row.install_job,
            row.package_type,
            row.receipt_defaults
        ],
    )?;
    one(count)
}

fn one(changed: usize) -> DatabaseResult<()> {
    if changed == 1 { Ok(()) } else { Err(rusqlite::Error::QueryReturnedNoRows.into()) }
}

fn publish(kind: Kind, row: &Row) -> io::Result<()> {
    let id = row.install_job.ok_or_else(conflict)?;
    jobs::complete_publication(kind, (&row.id, id), |tx| {
        let item = recovery::candidate(tx, kind, row)?;
        install(tx, kind, row)?;
        Ok(item)
    })
}

/// 调用者重验了目标收据及发布名、同步了改名两侧。
/// 没有实际任务的旧迁入不生成成功历史。
pub(in crate::server::proton) fn complete(kind: Kind, row: &Row) -> io::Result<()> {
    // 重建后根据最终目录接管的安装也可由真实的 publishing 任务结算，不覆盖其他未结操作。
    if row.state == "installed" {
        return publish(kind, row);
    }
    let journal = Journal::existing(kind)?.ok_or_else(conflict)?;
    journal.require(Some(row))?;
    match row.state.as_str() {
        "publishing" => publish(kind, row)?,
        "migrating" => {
            let mut db = database()?;
            let change = db
                .write_transaction(|tx| {
                    let change = recovery::prepare_install(tx, kind, row)?;
                    install(tx, kind, row)?;
                    Ok(change)
                })
                .map_err(io::Error::other)?;
            recovery::finish_install(&db, change, (kind, &row.id))?;
        }
        _ => return Err(conflict()),
    }
    journal.clear(row)
}

// 同一次提交的成功历史和安装行都存在时，掉电遗留的是清理工作，不是一次新发布。
pub(in crate::server::proton) fn committed(conn: &Connection, kind: Kind, row: &Row) -> rusqlite::Result<bool> {
    if !registered(conn, kind, row)? {
        return Ok(false);
    }
    if row.state == "migrating" {
        return Ok(true);
    }
    conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM install_history WHERE job_id=? AND kind=? AND release_id=?
        AND phase='complete')",
        params![row.install_job, kind.directory(), row.id],
        crate::server::database::first_column,
    )
}

/// 只在新取得类别锁之后清理。
/// 移除即使已无业务行，也必须让调用者先核对原名和隔离区。
pub(in crate::server::proton) fn settle(kind: Kind) -> io::Result<()> {
    let Some((journal, row)) = Journal::pending(kind)? else {
        return Ok(());
    };
    if row.state == "removing" {
        return Ok(());
    }
    let mut db = database()?;
    let conn = db.connection().map_err(io::Error::other)?;
    if committed(conn, kind, &row).map_err(io::Error::other)? {
        journal.clear(&row)?;
    }
    Ok(())
}

/// 只有未改名、属于本任务的预留可以撤销；
/// 目标是否仍空由持锁调用者检查。
pub(in crate::server::proton) fn abort(kind: Kind, id: &str, job: i64) -> io::Result<()> {
    let Some((journal, row)) = Journal::pending(kind)? else {
        return Ok(());
    };
    if row.id != id || row.install_job != Some(job) || row.state != "publishing" {
        return Ok(());
    }
    let mut db = database()?;
    if registered(db.connection().map_err(io::Error::other)?, kind, &row).map_err(io::Error::other)? {
        return Err(conflict());
    }
    journal.clear(&row)
}

pub(in crate::server::proton) fn removing(kind: Kind, original: &Row, proof: (&str, [u8; 16], [u8; 16])) -> io::Result<()> {
    let mut db = database()?;
    let mut row = lookup(db.connection().map_err(io::Error::other)?, kind, &original.id).map_err(io::Error::other)?.ok_or_else(conflict)?;
    if &row != original {
        return Err(conflict());
    }
    recovery::prepare_removal(kind, &row)?;
    // 固定实际树和新建私有隔离区两侧的凭据。
    // 只有这条日志存在后，卸载方才可改名。
    row.state = "removing".into();
    row.remove_token = Some(proof.0.into());
    row.object_id = Some(proof.1);
    row.staging_id = Some(proof.2);
    Journal::for_write(kind)?.save(None, &row)
}

pub(in crate::server::proton) fn detached(kind: Kind, original: &Row) -> io::Result<()> {
    let journal = Journal::existing(kind)?.ok_or_else(conflict)?;
    let mut row = journal.load()?.ok_or_else(conflict)?;
    if &row != original || row.state != "removing" || row.detached {
        return Err(conflict());
    }
    row.detached = true;
    journal.save(Some(original), &row)
}

// 只有隔离完成后才移除登记；保留成功下载历史，供展示与重试关联使用。
pub(in crate::server::proton) fn removed(kind: Kind, original: &Row) -> io::Result<()> {
    let journal = Journal::existing(kind)?.ok_or_else(conflict)?;
    let mut row = journal.load()?.ok_or_else(conflict)?;
    if row.state != "removing" || !row.detached {
        return Err(conflict());
    }
    // 此次调用可能同时推进了 detached；
    // 除这一位外，旧凭据的任何差异都是冲突。
    row.detached = original.detached;
    if &row != original {
        return Err(conflict());
    }
    row.detached = true;
    let change = recovery::deletion(kind, &row.id)?;
    let mut db = database()?;
    db.write_transaction(|tx| {
        // 上次 DELETE 已提交或主库重建时允许零行。
        // 不能借旧凭据删除同名的新安装。
        if registered(tx, kind, &row)? {
            let deleted =
                tx.execute("DELETE FROM managed_installations WHERE kind=? AND release_id=?", params![kind.directory(), row.id])?;
            one(deleted)?;
        }
        Ok(())
    })
    .map_err(io::Error::other)?;
    confirm_deletion(&db, change, (kind, &row.id))?;
    journal.clear(&row)
}

// 主库已提交，回读失败需保留原意图，下一持锁者仍然能够确认这次删除。
fn confirm_deletion(db: &Database, change: Option<String>, (kind, id): (Kind, &str)) -> io::Result<()> {
    let Some(change) = change else { return Ok(()) };
    let present = db
        .read_connection()
        .and_then(|conn| lookup(conn, kind, id).map_err(Into::into))
        .map_err(io::Error::other)
        .map_err(metadata::unprotected)?;
    if present.is_some() {
        return Err(metadata::unprotected(conflict()));
    }
    metadata::finish(Some(change), None)
}
