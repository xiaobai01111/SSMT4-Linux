//! 注册成功前固化冻结计划与校验清单；校验只在旧登记尚未迁移时读取旧位置。

mod migrate;
pub(crate) mod recovery;
mod storage;
#[cfg(test)]
mod tests;

use super::{deploy, registry::Installed};
use crate::server::{database, filesystem::storage_volume, task_cache};
pub(crate) use migrate::migrate;
use rusqlite::params;
use std::{fs::File, io, path::Path};
use storage::{CACHE, Job, Prepared, Sources};

const PLAN: &str = "plan.json";

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

fn at(operation: &str, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("{operation}：{error}"))
}

fn db_error(operation: &str, error: impl std::error::Error) -> io::Error {
    io::Error::other(format!("{operation}：{error}"))
}

// 与冻结计划读取采用同一安全打开边界，不接受可跳出任务目录的链接。
fn plan_file(task: &File) -> io::Result<File> {
    task_cache::open_record(task, PLAN.as_ref())?.ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "缺少原冻结安装计划"))
}

// installed 已由部署日志固定到本次发布的父目录；index 来自日志绑定的同一文件描述符。
pub(super) fn archive((id, plan_sha): (i64, &str), dirs: (&File, &File), integrity: Option<(&File, &str)>) -> io::Result<()> {
    let database = database::for_user()?;
    let db = database.read_connection().map_err(|e| db_error("打开安装元数据连接", e))?;
    let sha = (plan_sha, integrity.map(|(_, hash)| hash));
    let job = Job { db, id, sha };
    // 若上次已落库，只重放外置改名，不重新判断哪一份安装计划应当持久化。
    // 无论命中旧意图还是新建记录，只有外置位置完成同步后才能继续成功登记。
    let stored = match job.find()? {
        Some(saved) => saved,
        None => {
            let plan = plan_file(dirs.0)?;
            let payload = Prepared::copy(dirs, Sources { plan: (&plan, plan_sha), integrity })?;
            payload.save(job, dirs.0)?
        }
    };
    stored.publish(job, dirs)
}

// 只有已提交的改名意图能放宽部署白名单，不能凭 cache 这个名字放行第三方目录。
pub(super) fn owns_cache(id: i64, root: &File, sha: (&str, Option<&str>)) -> io::Result<bool> {
    let database = database::for_user()?;
    let db = database.read_connection().map_err(|e| db_error("打开安装归属连接", e))?;
    let job = Job { db, id, sha };
    let Some(expected) = job.find()?.and_then(|r| r.cache) else {
        return Ok(false);
    };
    let dir = task_cache::local_child(root, CACHE.as_ref())?;
    storage_volume::matches_packed(&dir, expected)
}

pub(super) enum Contents {
    Bytes(Vec<u8>),
    File(File),
}

type ReadRow = (Option<String>, bool, bool, Option<Vec<u8>>, Option<String>);

// 摘要一直来自精确匹配的登记；旧读路径不能承接已迁移但损坏的 BLOB 或磁盘路径。
pub(super) fn verification(row: &Installed, root: &File) -> io::Result<(Option<String>, Option<Contents>)> {
    let database = database::for_user()?;
    // 认证和读取绑定同一条 SQL 快照；登记的基线类型决定只读取哪一个 BLOB。
    let db = database.read_connection().map_err(|e| db_error("打开持久校验连接", e))?;
    let sql = "SELECT i.integrity_sha256, m.job_id IS NOT NULL AND m.stage_name IS NULL,
        COALESCE(m.plan_sha256=i.plan_sha256 AND m.integrity_sha256 IS i.integrity_sha256, true),
        CASE WHEN i.integrity_sha256 IS NULL THEN m.plan_bytes ELSE m.integrity_bytes END,
        CASE WHEN i.integrity_sha256 IS NULL THEN m.plan_path ELSE m.integrity_path END
        FROM game_installations i LEFT JOIN game_installed_metadata m USING(job_id)
        WHERE i.job_id=?1 AND i.game_id=?2 AND i.plan_sha256=?3";
    // 以登记的任务、游戏标识和计划摘要固定同一代安装，不接收其他任务的 BLOB。
    let (digest, ready, matched, bytes, path): ReadRow = db
        .query_row(sql, params![row.job_id, row.game_id, row.plan_sha256], |r| r.try_into())
        .map_err(|e| db_error("读取安装登记的校验凭据", e))?;
    if !matched {
        return Err(invalid("持久校验凭据与安装登记不符"));
    }
    let content = ready.then(|| open_contents(root, (bytes, path))).transpose()?;
    Ok((digest, content))
}

fn open_contents(root: &File, fields: (Option<Vec<u8>>, Option<String>)) -> io::Result<Contents> {
    if let (Some(bytes), _) = fields {
        return Ok(Contents::Bytes(bytes));
    }
    // 只按相对路径在持有的正式根重开，允许跨卷复制改变目录 inode。
    let relative = fields.1.ok_or_else(|| invalid("缺少持久校验凭据位置"))?;
    let source = deploy::regular(root, Path::new(&relative)).map_err(|e| at("打开持久校验凭据", e))?;
    Ok(Contents::File(source))
}
