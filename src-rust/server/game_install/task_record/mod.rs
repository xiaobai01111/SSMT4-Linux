//! 父任务以共享 SQLite 为准，目录身份只授予原任务使用缓存的权限。
//! 读取不触发结构迁移；启动检查输入后才可能提交父记录和旧文件隔离意图。

mod legacy_storage;
mod observations;
pub(crate) use observations::{check_move, high_water, legacy_high_water, members_retired};

use crate::server::{
    config::{Config, DATABASE_FILE},
    database,
    download::object_identity,
    filesystem::FileMark,
    task_cache,
};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::{self, File},
    io::{self, Read},
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

// 文件名只作为升级入口，当前宿主不会再用它保存新状态。
const LEGACY: &str = "game.json";
const SELECT: &str = "SELECT record FROM download_tasks WHERE job_id=?1 AND kind='game'";

// 投影只借身份和阶段，实际调用者仍按自己的业务结构解码。
// 共用投影不替代调用者对冻结计划、阶段和历史的校验。
#[derive(Deserialize)]
struct Header {
    id: i64,
    directory: Option<[u8; 16]>,
    phase: Phase,
    settled: Option<bool>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Phase {
    Complete,
    Cancelled,
    Failed,
    #[serde(other)]
    Active,
}

impl Header {
    fn for_task(record: &str, id: i64) -> io::Result<Self> {
        let header: Self = serde_json::from_str(record)?;
        if id <= 0 || header.id != id {
            return Err(invalid());
        }
        Ok(header)
    }

    // dev/ino 与下载账本使用同一编码；编号目录的名字本身不保证仍是原对象。
    fn attached(&self, dir: &File) -> io::Result<bool> {
        Ok(self.directory == Some(object_identity(dir)?))
    }

    // 结算后的旧目录可能已搬盘；只允许用终态判断跳过恢复，不能消费缓存凭据。
    fn terminal(&self) -> bool {
        !matches!(self.phase, Phase::Active)
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "游戏父任务与编号或目录身份不符")
}

// 热读不建库、不迁移；已存在但不受支持的库不能降级为旧日志。
pub(crate) fn open_at(path: &Path) -> io::Result<Option<Connection>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => (),
        Ok(_) => return Err(invalid()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let db = Connection::open_with_flags(path, flags).map_err(io::Error::other)?;
    db.busy_timeout(Duration::from_secs(5)).map_err(io::Error::other)?;
    Ok(database::initialized_table(&db, "download_tasks").map_err(io::Error::other)?.then_some(db))
}

// 生产热读只借活动布局；盘点使用 load_from 复用自己的连接。
pub(crate) fn load<T: DeserializeOwned>(id: i64, dir: &File) -> io::Result<Option<T>> {
    let config = Config::for_user()?;
    match open_at(&config.directory().join(DATABASE_FILE))? {
        Some(db) => load_from(&db, id, dir),
        None => load_legacy(id, dir),
    }
}

// 盘点共用已有连接，也不导入或消耗此前尚未处理的旧日志。
// SQL 命中后绝不回退，以免旧文件覆盖已提交的控制意图。
pub(crate) fn load_from<T: DeserializeOwned>(db: &Connection, id: i64, dir: &File) -> io::Result<Option<T>> {
    let mut stmt = db.prepare(SELECT).map_err(io::Error::other)?;
    let row = stmt.query_row([id], |row| {
        let value = row.get_ref(0)?;
        Ok(value.as_str().map_err(io::Error::other).and_then(|text| decode_bound(text, id, dir)))
    });
    match row.optional().map_err(io::Error::other)? {
        Some(result) => result.map(Some),
        None => load_legacy(id, dir),
    }
}

// 盘点已核对父记录的身份；年龄只影响保留期，不是磁盘认领凭据。
// 导入源的 mtime 与 SQLite 使用相同的纳秒单位，保留期不因切换存储而缩短。
pub(crate) fn updated_at(db: &Connection, id: i64, dir: &File) -> io::Result<Option<SystemTime>> {
    let sql = "SELECT updated_ns FROM download_tasks WHERE job_id=?1 AND kind='game'";
    let time = db.query_row(sql, [id], |row| row.get::<_, i64>(0)).optional().map_err(io::Error::other)?;
    if let Some(nanos) = time {
        let nanos = u64::try_from(nanos).map_err(io::Error::other)?;
        return UNIX_EPOCH.checked_add(Duration::from_nanos(nanos)).map(Some).ok_or_else(invalid);
    }
    task_cache::open_record(dir, LEGACY.as_ref())?.map(|file| file.metadata()?.modified()).transpose()
}

fn decode_bound<T: DeserializeOwned>(text: &str, id: i64, dir: &File) -> io::Result<T> {
    let header = Header::for_task(text, id)?;
    if !header.attached(dir)? {
        return Err(invalid());
    }
    Ok(serde_json::from_str(text)?)
}

pub(crate) fn load_legacy<T: DeserializeOwned>(id: i64, dir: &File) -> io::Result<Option<T>> {
    // 无配置库时仍使用同样的身份检查，不根据叶名猜测父号。
    legacy(dir)?.map(|(_, text)| decode_bound(&text, id, dir)).transpose()
}

// 打开时拒绝硬链接和子挂载；迁移保留句柄，解绑前还需重查路径。
fn legacy(dir: &File) -> io::Result<Option<(File, String)>> {
    let Some(mut file) = task_cache::open_record(dir, LEGACY.as_ref())? else {
        return Ok(None);
    };
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    Ok(Some((file, text)))
}

pub(crate) fn save(db: &Connection, (id, dir): (i64, &File), record: &impl Serialize) -> io::Result<()> {
    let text = serde_json::to_string(record)?;
    let header = Header::for_task(&text, id)?;
    if !header.attached(dir)? {
        return Err(invalid());
    }
    // 不允许后来取得同号目录的一方覆盖前代；同一任务仍可正常推进阶段。
    // 保持旧印记及隔离待办，阶段更新不可取消未完成的迁移清理。
    let sql = "INSERT INTO download_tasks(job_id,kind,record,updated_ns) VALUES(?1,'game',?2,?3)
        ON CONFLICT(job_id) DO UPDATE SET record=excluded.record,updated_ns=excluded.updated_ns
        WHERE download_tasks.kind='game' AND json_extract(download_tasks.record,'$.directory')=json_extract(excluded.record,'$.directory')";
    let changed = db.execute(sql, params![id, text, nanos(SystemTime::now())?]).map_err(io::Error::other)?;
    if changed != 1 {
        return Err(invalid());
    }
    Ok(())
}

// 批量恢复独占业务宿主。先完成业务校验，再提交父头和可重放的文件隔离意图。
pub(super) fn restore<T: DeserializeOwned>(
    db: &Connection,
    task: (i64, &File),
    validate: impl FnOnce(&T) -> io::Result<()>,
) -> io::Result<Option<T>> {
    if !db.is_autocommit() {
        return Err(io::Error::other("导入游戏父任务需要独立提交"));
    }
    let id = task.0;
    let saved: Option<String> = db.query_row(SELECT, [id], crate::server::database::first_column).optional().map_err(io::Error::other)?;
    let Some(text) = saved else {
        return import_legacy(db, task, validate);
    };
    let Some(record) = validate_restored(&text, task, validate)? else {
        return Ok(None);
    };
    legacy_storage::resume(db, task)?;
    Ok(Some(record))
}

fn validate_restored<T: DeserializeOwned>(
    text: &str,
    (id, dir): (i64, &File),
    validate: impl FnOnce(&T) -> io::Result<()>,
) -> io::Result<Option<T>> {
    let record = serde_json::from_str(text)?;
    validate(&record)?;
    let header = Header::for_task(text, id)?;
    if header.attached(dir)? {
        return Ok(Some(record));
    }
    // 搬盘终态由安装历史识别，但只能跳过缓存恢复，不能重新绑定原权属。
    if header.terminal() && header.settled == Some(true) {
        return Ok(None);
    }
    Err(invalid())
}

fn import_legacy<T: DeserializeOwned>(
    db: &Connection,
    task: (i64, &File),
    validate: impl FnOnce(&T) -> io::Result<()>,
) -> io::Result<Option<T>> {
    let Some(mut file) = task_cache::open_record(task.1, LEGACY.as_ref())? else {
        return Ok(None);
    };
    // 正文和印记必须属于同一次读取；不能因原 inode 未变而回收已改写的文件。
    let (stamp, time) = FileMark::measured(&file)?;
    let mut text = String::new();
    file.read_to_string(&mut text)?;
    if stamp != FileMark::capture(&file)? {
        return Err(invalid());
    }
    let Some(record) = validate_restored(&text, task, validate)? else {
        return Ok(None);
    };
    legacy_storage::import(db, task, (&text, &stamp, time))?;
    Ok(Some(record))
}

fn nanos(time: SystemTime) -> io::Result<i64> {
    i64::try_from(time.duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos()).map_err(io::Error::other)
}

fn stored(db: &Connection, id: i64) -> io::Result<Option<(String, Option<String>)>> {
    // 清理完成后仍保留印记，用来区分本地导入和新建父任务。
    let sql = "SELECT record,legacy_mark FROM download_tasks WHERE job_id=?1 AND kind='game'";
    let result = db.query_row(sql, [id], |row| row.try_into()).optional();
    result.map_err(io::Error::other)
}

#[cfg(test)]
mod tests;
