//! 所有可写对象绑定私有目录句柄。外部的标识同时核对目录、索引和协议身份。
use super::{invalid, sql};
use crate::server::filesystem::{
    descriptor, fixed_logs_path, locations::open_control, open_child, open_existing, storage_base, write_new_at,
};
use rusqlite::{Connection, OpenFlags};
use rustix::fs::{Mode, OFlags, RenameFlags, openat, renameat_with};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

const MARK: &str = "metadata-v1";
const INDEX: &str = "index.sqlite3";

// 与日志共用当前环境的默认数据根，不读取可能已迁移的活动布局。
pub(super) fn path() -> io::Result<PathBuf> {
    Ok(fixed_logs_path()?.with_file_name("Metadata"))
}

fn home() -> io::Result<File> {
    // 先验证项目根或用户主目录，再通过句柄向下检查。
    checked_directory(open_existing(&storage_base()?)?, false)
}

// 固定父目录允许用户读取自己的常规目录；索引、标识和对象不允许其他用户读写。
fn check_owner(m: &std::fs::Metadata, private: bool) -> io::Result<()> {
    let mask = if private { 0o077 } else { 0o022 };
    if m.uid() != rustix::process::geteuid().as_raw() || m.mode() & mask != 0 {
        return Err(invalid("恢复库所有者或权限无效"));
    }
    Ok(())
}

// 打开父目录时使用目录描述符；后续的 openat 不再信任布局中的路径。
fn checked_directory(file: File, private: bool) -> io::Result<File> {
    check_owner(&file.metadata()?, private)?;
    Ok(file)
}

fn sub(parent: &File, name: &str, private: bool) -> io::Result<File> {
    let file = openat(parent, name, OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?;
    checked_directory(file.into(), private)
}

// 只有首次初始化能创建这些目录；已有目录仍需验证，不能补改权限或接管。
fn create_sub(parent: &File, name: &str, private: bool) -> io::Result<File> {
    checked_directory(open_child(parent, Path::new(name))?, private)
}

/// 先用 O_PATH 固定 inode，不以读权限打开未经检查的设备或管道。
pub(super) fn leaf(parent: &File, name: &str) -> io::Result<File> {
    let pin = pin_leaf(parent, name)?;
    let opened = File::open(descriptor(&pin))?;
    Ok(opened)
}

// SQLite 使用进程级文件锁。检查数据库 inode 只持 O_PATH，不打开并关闭数据 FD。
fn pin_leaf(parent: &File, name: &str) -> io::Result<File> {
    let pin: File = openat(parent, name, OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC, Mode::empty())?.into();
    let m = pin.metadata()?;
    check_owner(&m, true)?;
    // 硬链接的内容可从其他文件名写入，不能当作恢复库的不可变对象。
    if !m.is_file() || m.nlink() != 1 {
        return Err(invalid("恢复库条目必须是无硬链接的普通文件"));
    }
    Ok(pin)
}

// 控制目录中的见证不随活动数据根迁移；同名替换的目录或数据库不是原库。
#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Marker {
    version: u32,
    id: String,
    directory: (u64, u64),
    index: (u64, u64),
}
fn identity(f: &File) -> io::Result<(u64, u64)> {
    let m = f.metadata()?;
    Ok((m.dev(), m.ino()))
}

fn absent_ok<T>(opened: io::Result<T>) -> io::Result<Option<T>> {
    match opened {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        // 权限和类型错误不是缺失，不能交给首次初始化处理。
    }
}

fn marker(home: &File) -> io::Result<Option<Marker>> {
    let found = open_control(home).and_then(|c| leaf(&c, MARK));
    absent_ok(found)?.map(|file| serde_json::from_reader(file.take(2048)).map_err(Into::into)).transpose()
}

pub(super) struct Store {
    pub db: Connection,
    pub objects: File,
    _directory: File,
}
impl Store {
    /// 目录锁跨越对象发布与索引提交；每次进入前应已持有所属业务或布局锁。
    pub fn with_objects<T>(&mut self, f: impl FnOnce(&mut Self) -> io::Result<T>) -> io::Result<T> {
        self.objects.lock()?;
        let result = f(self);
        // 无论业务结果如何都释放句柄上的锁，而不是等 Store 析构。
        let unlocked = self.objects.unlock();
        result.and_then(|value| unlocked.map(|()| value))
    }

    /// 不创建缺失的标识/索引。标识缺失但存在目录同样是冲突，不接管其内容。
    pub fn existing() -> io::Result<Option<Self>> {
        let home = home()?;
        let mark = marker(&home)?;
        let root = sub(&home, ".SSMT4-Linux", false).and_then(|p| sub(&p, "Metadata", true));
        match (mark, root) {
            (None, Err(e)) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            (None, Ok(_)) => Err(invalid("固定 Metadata 已存在但无初始化标识")),
            (_, Err(e)) => Err(io::Error::new(e.kind(), format!("固定恢复库不可访问：{e}"))),
            (Some(mark), Ok(dir)) => Self::open_index(dir, &mark).map(Some),
        }
    }

    fn open_index(dir: File, mark: &Marker) -> io::Result<Self> {
        let index = pin_leaf(&dir, INDEX)?;
        mark.verify(&dir, &index)?;
        check_sidecars(&dir)?;
        let objects = sub(&dir, "objects", true)?;
        // 不带 CREATE。索引失去原名字时绝不能用新的空数据库代替。
        let db =
            Connection::open_with_flags(descriptor(&dir).join(INDEX), OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX)
                .map_err(sql)?;
        configure(&db)?;
        mark.check_protocol(&db)?;
        Ok(Self { db, objects, _directory: dir })
    }

    /// 只在布局独占区首次建立；先填充并同步私有暂存库，再无替换发布，标识最后写。
    pub fn initial(fill: impl FnOnce(&mut Self) -> io::Result<()>) -> io::Result<()> {
        if Self::existing()?.is_some() {
            return Err(invalid("恢复库已建立"));
        }
        let home = home()?;
        let control = open_control(&home)?;
        let data = create_sub(&home, ".SSMT4-Linux", false)?;
        let mut tmp = tempfile::Builder::new()
            .prefix(".metadata-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(descriptor(&data))?;
        let dir = File::open(tmp.path())?;
        let objects = create_sub(&dir, "objects", true)?;
        write_new_at(&dir, INDEX.as_ref(), |_| Ok(()))?;
        // 初始化里的 FD 只在私有暂存目录内使用，此时还没有并发 SQLite 持锁者。
        let index = leaf(&dir, INDEX)?;
        let db = Connection::open_with_flags(tmp.path().join(INDEX), OpenFlags::SQLITE_OPEN_READ_WRITE).map_err(sql)?;
        configure(&db)?;
        db.execute_batch(include_str!("index.sql")).map_err(sql)?;
        let mark = Marker { version: 1, id: uuid::Uuid::new_v4().to_string(), directory: identity(&dir)?, index: identity(&index)? };
        let identified = db.execute("INSERT INTO identity VALUES(?)", [&mark.id]);
        identified.map_err(sql)?;
        let mut store = Self { db, objects, _directory: dir };
        fill(&mut store)?;
        // 库文件与目录条目都先同步，再释放 SQLite 文件锁并发布目录名字。
        index.sync_all()?;
        store._directory.sync_all()?;
        drop(store);
        let name = tmp.path().file_name().ok_or_else(|| invalid("暂存目录无名"))?;
        renameat_with(&data, name, &data, "Metadata", RenameFlags::NOREPLACE)?;
        // 已移交目录；不能让 TempDir 的析构再尝试清理旧名字。
        tmp.disable_cleanup(true);
        data.sync_all()?;
        // 标识是完成信号；如果在发布后中断，下次停在冲突态而非接管未知目录。
        write_new_at(&control, MARK.as_ref(), |f| f.write_all(&serde_json::to_vec(&mark)?))
    }
}

impl Marker {
    fn verify(&self, directory: &File, index: &File) -> io::Result<()> {
        if self.version != 1 || self.directory != identity(directory)? || self.index != identity(index)? {
            return Err(invalid("恢复库标识或版本不符"));
        }
        Ok(())
    }

    fn check_protocol(&self, db: &Connection) -> io::Result<()> {
        let protocol = "SELECT id FROM identity WHERE (SELECT user_version FROM pragma_user_version)=1
             AND (SELECT application_id FROM pragma_application_id)=1397576756";
        let id: String = db.query_row(protocol, [], |row| row.get(0)).map_err(sql)?;
        if id != self.id {
            return Err(invalid("恢复库身份不符"));
        }
        Ok(())
    }
}

// SQLite 自行处理其日志，但只有验证过的现有常规文件才可交给它打开。
// 尤其不能通过同名 WAL 或 journal 把对 SQLite 的访问重定向到别处。
fn check_sidecars(dir: &File) -> io::Result<()> {
    ["index.sqlite3-journal", "index.sqlite3-wal", "index.sqlite3-shm"]
        .into_iter()
        .try_for_each(|name| absent_ok(pin_leaf(dir, name)).map(drop))
}

// 恢复库用独立连接和持久协议；不要沿用活动数据库的迁移与连接设置。
fn configure(db: &Connection) -> io::Result<()> {
    db.busy_timeout(std::time::Duration::from_secs(3)).map_err(sql)?;
    db.execute_batch("PRAGMA foreign_keys=ON; PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;").map_err(sql)
}

/// 迁移只认精确的固定路径及其有效见证，不把自定义根的同名目录排除在外。
pub(crate) fn is_managed_fixed(target: &Path) -> io::Result<bool> {
    if target != path()? {
        return Ok(false);
    }
    Store::existing().map(|s| s.is_some())
}
