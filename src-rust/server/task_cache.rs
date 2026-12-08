//! 共用活动数据根；正文、任务状态和恢复日志使用同一个正整数编号。

use super::{
    filesystem::{UserDirs, descriptor, open_existing, write_at},
    game_install::task_record,
    task_id,
};
use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags, mkdirat, openat2, unlinkat};
use rustix::io::Errno;
use serde::{Serialize, de::DeserializeOwned};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, BufReader, BufWriter, Write},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

// 活动根可以位于用户指定磁盘，但不能让其他用户替换任务号、进度文件或暂存目录。
fn owned(meta: &fs::Metadata) -> io::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & 0o022 != 0 {
        return Err(io::Error::new(io::ErrorKind::PermissionDenied, "任务缓存目录所有者或写权限异常"));
    }
    Ok(())
}

// cache 或任务号若是挂载别名，后续清理可能落到正式安装树；只允许主数据根本身挂载。
pub(crate) fn local_child(parent: &File, name: &OsStr) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let policy = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
    let dir = File::from(openat2(parent, leaf(name)?, flags, Mode::empty(), policy)?);
    owned(&dir.metadata()?)?;
    Ok(dir)
}

// 父目录已由调用者固定；逐级创建不依赖可被换绑的绝对路径。
pub(crate) fn child(parent: &File, name: &OsStr) -> io::Result<File> {
    owned(&parent.metadata()?)?;
    let name = leaf(name)?;
    match mkdirat(parent, name, Mode::RWXU) {
        Ok(()) => parent.sync_all()?,
        Err(Errno::EXIST) => (),
        Err(error) => return Err(error.into()),
    }
    local_child(parent, name)
}

/// 持久记录使用正常路径；实际打开受管路径时从本次核验的数据根解析。
pub(crate) fn open_business_path(path: &Path) -> io::Result<File> {
    if let Some(opened) = super::filesystem::storage_volume::with_data_path(path, open_relative_directory) {
        return opened;
    }
    let dirs = UserDirs::current()?;
    let data = dirs.data_dir();
    let Ok(relative) = path.strip_prefix(&data) else {
        return open_existing(path);
    };
    open_relative_directory(&dirs.open_data_dir()?, relative)
}

fn open_relative_directory(root: &File, relative: &Path) -> io::Result<File> {
    if relative.as_os_str().is_empty() {
        return root.try_clone();
    }
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let policy = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
    Ok(File::from(openat2(root, relative, flags, Mode::empty(), policy)?))
}

// 每次从活动布局取主数据根，不从配置目录推断；用户可将两者设在不同磁盘。
pub(crate) fn root() -> io::Result<PathBuf> {
    let dirs = UserDirs::current()?;
    let data = dirs.open_data_dir()?;
    child(&data, OsStr::new("cache"))?;
    Ok(dirs.data_dir().join("cache"))
}

fn leaf(name: &OsStr) -> io::Result<&OsStr> {
    let path = Path::new(name);
    if path.file_name() != Some(path.as_os_str()) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "缓存条目必须是单一文件名"));
    }
    Ok(path.as_os_str())
}

// 保留既有 ErrorKind 与文案；盘点可以只跳过无法确权的对象，绝不吞掉真正的磁盘错误。
#[derive(Debug, thiserror::Error)]
#[error("缓存记录必须是独立普通文件")]
pub(crate) struct RecordNotRegular;

// 归属判断和空间计量都使用同一描述符；绑定挂载也不能将记录引到任务目录外。
pub(crate) fn open_record(dir: &File, name: &OsStr) -> io::Result<Option<File>> {
    // 先以 O_PATH 核对文件类型，避免打开设备或阻塞于 FIFO。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let policy = ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS | ResolveFlags::BENEATH;
    let pinned: File = match openat2(dir, leaf(name)?, flags, Mode::empty(), policy) {
        Ok(fd) => fd.into(),
        Err(Errno::NOENT) => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let meta = pinned.metadata()?;
    // 硬链接即使指向普通文件也不是本任务独占的日志，绝不用于认领磁盘内容。
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other(RecordNotRegular));
    }
    owned(&meta)?;
    let file = File::open(descriptor(&pinned))?;
    Ok(Some(file))
}

pub(crate) fn load<T: DeserializeOwned>(dir: &File, name: &OsStr) -> io::Result<Option<T>> {
    let Some(file) = open_record(dir, name)? else {
        return Ok(None);
    };
    serde_json::from_reader(BufReader::new(file)).map(Some).map_err(io::Error::from)
}

// 序列化直接写到同目录临时文件；
// flush 后 write_at 才会同步文件、改名并同步父目录。
pub(crate) fn save<T: Serialize>(dir: &File, name: &OsStr, value: &T) -> io::Result<()> {
    write_at(dir, leaf(name)?, |file| {
        let mut out = BufWriter::new(file);
        serde_json::to_writer(&mut out, value)?;
        out.flush()
    })
}

// 只有叶文件不存在才是缓存未命中。
// 解析失败必须上报，不能把损坏的记录当成新任务。
pub(crate) fn read_json<T: DeserializeOwned>(dir: &Path, name: &str) -> io::Result<Option<T>> {
    load(&open_business_path(dir)?, OsStr::new(name))
}

pub(crate) fn write_json<T: Serialize>(dir: &Path, name: &str, value: &T) -> io::Result<()> {
    save(&open_business_path(dir)?, OsStr::new(name), value)
}

// 只解绑给定叶名而不遍历；调用方负责证明业务所有权，父目录在解绑和同步期间固定。
pub(crate) fn remove_file(dir: &Path, name: &str) -> io::Result<()> {
    remove_at(&open_business_path(dir)?, name)
}

pub(crate) fn remove_at(parent: &File, name: &str) -> io::Result<()> {
    match unlinkat(parent, leaf(OsStr::new(name))?, AtFlags::empty()) {
        Ok(()) => parent.sync_all(),
        Err(Errno::NOENT) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

const SEQUENCE: &str = "sequence.json";

fn lock_allocator(root: &Path) -> io::Result<File> {
    let parent = open_business_path(root)?;
    parent.lock()?;
    Ok(parent)
}

#[cfg(test)]
pub(crate) fn allocate(root: &Path) -> io::Result<i64> {
    allocate_for_download(root, None)
}

pub(crate) fn allocate_for_download(root: &Path, database: Option<&File>) -> io::Result<i64> {
    allocate_with(root, 0, || {
        // 只有编号高水位丢失才读取共享库；不创建配置或改变普通下载协议。
        let db = database.map(task_record::open_in).transpose()?.flatten();
        let conn = db.as_ref().map(|database| database.read_connection().map_err(io::Error::other)).transpose()?;
        occupied_high_water(root, conn)
    })
}

pub(crate) fn allocate_after(root: &Path, floor: i64, db: &rusqlite::Connection) -> io::Result<i64> {
    allocate_with(root, floor, || occupied_high_water(root, Some(db)))
}

// 先持久化高水位再交付目录；崩溃最多跳号，不能让两项任务共用同一缓存。根锁只覆盖分配。
fn allocate_with(root: &Path, floor: i64, recover: impl FnOnce() -> io::Result<i64>) -> io::Result<i64> {
    let parent = lock_allocator(root)?;
    // 用户清空缓存后，安装调用者用持久历史和收据提供下界，避免新任务冒用旧编号。
    let mut last = previous_number(&parent, recover)?.max(floor);
    loop {
        last = task_id::next(last)?;
        match mkdirat(&parent, last.to_string().as_str(), Mode::RWXU) {
            Ok(()) => break,
            Err(Errno::EXIST) => continue,
            Err(e) => return Err(e.into()),
        }
    }
    save(&parent, SEQUENCE.as_ref(), &last)?;
    Ok(last)
}

// 兼容没有 sequence 的旧缓存。
// 有效高水位存在时，普通下载无需重扫安装计划。
fn previous_number(dir: &File, recover: impl FnOnce() -> io::Result<i64>) -> io::Result<i64> {
    match load::<i64>(dir, SEQUENCE.as_ref())? {
        Some(n) if n >= 0 => Ok(n),
        Some(_) => Err(io::Error::other("任务编号高水位无效")),
        None => recover(),
    }
}

// 子传输不在 cache 顶层建目录；
// 高水位文件意外丢失时，父日志仍保留尚未使用的整段编号。
// 高水位按编号闭区间计算，不以已经建立的 transfers 子目录数量推算。
fn occupied_high_water(root: &Path, db: Option<&rusqlite::Connection>) -> io::Result<i64> {
    let mut highest = db.map(task_record::high_water).transpose()?.unwrap_or_default();
    for id in entries(root)? {
        let (_, dir) = open_task(root, id)?;
        highest = highest.max(task_record::legacy_high_water(db, id, &dir)?);
        highest = highest.max(super::migoto::downloads::high_water(id, &dir)?);
        highest = highest.max(super::game_install::media_high_water(id, &dir)?);
    }
    Ok(highest)
}

pub(crate) fn range_end(first: i64, count: usize, snowflake: bool) -> io::Result<i64> {
    count
        .checked_sub(1)
        .and_then(|offset| task_id::member(first, offset, snowflake))
        .ok_or_else(|| io::Error::other("子传输编号范围无效或溢出"))
}

pub(crate) fn reserve_range(root: &Path, count: usize, db: &rusqlite::Connection) -> io::Result<i64> {
    let parent = lock_allocator(root)?;
    let last = load::<i64>(&parent, SEQUENCE.as_ref())?
        .unwrap_or_default()
        .max(occupied_high_water(root, Some(db))?)
        .max(super::game_install::registry::database_floor(db)?);
    let first = task_id::next(last)?;
    // 先同步整个区间的末号，父日志才能发布分包；区间跨毫秒时跳过节点位。
    save(&parent, SEQUENCE.as_ref(), &range_end(first, count, true)?)?;
    Ok(first)
}

pub(crate) fn task_dir(root: &Path, id: i64) -> io::Result<PathBuf> {
    open_task(root, id).map(|(path, _)| path)
}

pub(crate) fn open_task(root: &Path, id: i64) -> io::Result<(PathBuf, File)> {
    if id <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "任务编号必须为正数"));
    }
    let name = id.to_string();
    let directory = local_child(&open_business_path(root)?, OsStr::new(&name))?;
    Ok((root.join(name), directory))
}

// 数字名称不是删除凭据；这里只枚举真实目录，读者再以对应状态文件验证归属。
pub(crate) fn entries(root: &Path) -> io::Result<Vec<i64>> {
    let parent = open_business_path(root)?;
    let mut ids = Vec::new();
    for entry in fs::read_dir(descriptor(&parent))? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().and_then(|s| s.parse::<i64>().ok()) else {
            continue;
        };
        if id > 0 && name == OsStr::new(&id.to_string()) && entry.file_type()?.is_dir() {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn recovers_reserved_snowflakes_when_high_water_file_is_lost() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let database =
            crate::server::database::Database::open_at(&root.join(crate::server::config::DATABASE_FILE)).map_err(io::Error::other)?;
        let db = database.read_connection().map_err(io::Error::other)?;
        let parent = allocate_after(root, 0, db)?;
        let (path, dir) = open_task(root, parent)?;
        // 至少跨一个雪花毫秒；只落父记录，模拟还未启动任何成员时高水位文件丢失。
        let count = 4_097_000;
        let first = reserve_range(root, count, db)?;
        let range = serde_json::json!({"id":parent, "phase":"downloading",
            "directory":crate::server::download::object_identity(&dir)?,
            "first_transfer":first, "transfer_count":count, "snowflake_transfers":true});
        task_record::save(db, (parent, &dir), &range)?;
        // 缓存父目录也清掉，仍由共享库保留没有创建过的成员编号。
        fs::remove_dir(path)?;
        remove_file(root, "sequence.json")?;
        assert!(allocate_for_download(root, Some(&open_existing(root)?))? > range_end(first, count, true)?);
        Ok(())
    }

    // 两个引用同一 inode 的名字，即使都在数据根下，也不能当作某个任务独占的恢复状态。
    #[test]
    fn refuses_linked_journal_without_touching_original() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        let data = temp.path();
        write_json(data, "original", &42)?;
        fs::hard_link(data.join("original"), data.join("checkpoint"))?;
        assert!(read_json::<i64>(data, "checkpoint").is_err());
        fs::remove_file(data.join("checkpoint"))?;
        symlink("original", data.join("checkpoint"))?;
        assert!(write_json(data, "checkpoint", &99).is_err());
        assert_eq!(read_json::<i64>(data, "original")?, Some(42));
        Ok(())
    }
}
