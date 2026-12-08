//! SQLite 的 Unix VFS 会展开 `/proc/self/fd` 并被 NOFOLLOW 拒绝；只允许原样解析本次已固定的主库名。

use crate::server::filesystem::{descriptor, mount_id};
use rusqlite::{Connection, OpenFlags, ffi};
use rustix::{
    fs::{FileType, lstat},
    io::Errno,
};
use std::{
    cell::{Cell, UnsafeCell},
    collections::HashMap,
    ffi::{CStr, CString, OsStr, c_char, c_int},
    fs::File,
    io,
    ops::Deref,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    ptr,
    sync::{Arc, LazyLock, Mutex, Weak},
};

const WRITER: &CStr = c"ssmt4-pinned-unix";
const READER: &CStr = c"ssmt4-read-only-unix";
type DirectoryKey = (u64, u64, u64);
static DIRECTORIES: LazyLock<Mutex<HashMap<DirectoryKey, Weak<File>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

thread_local! {
    // xFullPathname 在 sqlite3_open_v2 同步执行；其他 SQL 提供的路径一律不受理。
    static OPENING: Cell<*const c_char> = const { Cell::new(ptr::null()) };
}

#[derive(Debug)]
pub(super) struct Directory(Arc<File>);

pub(in crate::server) struct PinnedConnection {
    connection: Connection,
    _directory: Directory,
}

impl PinnedConnection {
    pub(super) fn new(connection: Connection, directory: Directory) -> Self {
        Self { connection, _directory: directory }
    }
}

impl Deref for PinnedConnection {
    type Target = Connection;
    fn deref(&self) -> &Connection {
        &self.connection
    }
}

impl Directory {
    pub(super) fn pin(file: &File) -> io::Result<Self> {
        let meta = file.metadata()?;
        // 同一 inode 在不同绑定挂载中可能拥有不同的子挂载，不能复用该别名。
        let key = (meta.dev(), meta.ino(), mount_id(file)?);
        let mut directories = DIRECTORIES.lock().map_err(|_| io::Error::other("SQLite 目录引用锁已损坏"))?;
        if let Some(existing) = directories.get(&key).and_then(Weak::upgrade) {
            return Ok(Self(existing));
        }
        // 同一进程中 SQLite 的 WAL 共享内存节点记住第一次打开时的路径，最后一个连接才清理它。
        directories.retain(|_, anchor| anchor.strong_count() != 0);
        let shared = Arc::new(file.try_clone()?);
        directories.insert(key, Arc::downgrade(&shared));
        Ok(Self(shared))
    }

    pub(super) fn file(&self) -> &File {
        &self.0
    }

    // 只能在已固定目录下打开单个末级名；不能靠 VFS 解析任意相对路径。
    pub(super) fn open_vfs(&self, name: &OsStr, flags: OpenFlags, diagnostic: bool) -> rusqlite::Result<Connection> {
        if Path::new(name).file_name() != Some(name) {
            return Err(rusqlite::Error::InvalidPath(Path::new(name).into()));
        }
        let vfs = vfs(diagnostic).map_err(|code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None))?;
        let path = descriptor(self.file()).join(name);
        let exact = CString::new(path.as_os_str().as_bytes()).map_err(|_| rusqlite::Error::InvalidPath(path.clone()))?;
        let flags = flags | OpenFlags::SQLITE_OPEN_NOFOLLOW | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE;
        let uri = diagnostic.then(|| diagnostic_uri(&path)).transpose()?;
        let (input, flags) = match &uri {
            Some(uri) => (Path::new(uri.as_str()), flags | OpenFlags::SQLITE_OPEN_URI),
            None => (path.as_path(), flags),
        };
        // 使用实际路径校验回调，不以传入 SQLite 的带参数 URI 作为信任锚。
        struct Reset(*const c_char);
        impl Drop for Reset {
            fn drop(&mut self) {
                OPENING.set(self.0);
            }
        }
        // 入口返回或展开时都恢复此前的线程局部值，CString 在同步打开结束前保持有效。
        let _reset = Reset(OPENING.replace(exact.as_ptr()));
        Connection::open_with_flags_and_vfs(input, flags, vfs)
    }
}

fn diagnostic_uri(path: &Path) -> rusqlite::Result<url::Url> {
    // readonly_shm 禁止在 WAL 读事务中创建或改写共享索引。
    let mut uri = url::Url::from_file_path(path).map_err(|_| rusqlite::Error::InvalidPath(path.into()))?;
    uri.set_query(Some("readonly_shm=1"));
    Ok(uri)
}

struct RegisteredVfs {
    // 注册链表只借用地址，分配在进程生命周期内不能回收或移动。
    _vfs: Box<UnsafeCell<ffi::sqlite3_vfs>>,
}

// 指针及回调均来自进程级 SQLite；SQLite 自己同步修改注册链表。
unsafe impl Send for RegisteredVfs {}
unsafe impl Sync for RegisteredVfs {}

fn vfs(diagnostic: bool) -> Result<&'static CStr, c_int> {
    // 两个注册项各保持自身生命周期；诊断回调不替换正常写连接的 VFS。
    static PINNED: LazyLock<Result<RegisteredVfs, c_int>> = LazyLock::new(|| register(WRITER, false));
    static DIAGNOSTIC: LazyLock<Result<RegisteredVfs, c_int>> = LazyLock::new(|| register(READER, true));
    let slot = if diagnostic { &DIAGNOSTIC } else { &PINNED };
    slot.as_ref().map(|_| if diagnostic { READER } else { WRITER }).map_err(|&error| error)
}

fn register(name: &'static CStr, diagnostic: bool) -> Result<RegisteredVfs, c_int> {
    static REGISTER: Mutex<()> = Mutex::new(());
    // 两种 VFS 可能由不同线程第一次打开，以同一顺序锁串行写注册链表。
    let _lock = REGISTER.lock().map_err(|_| ffi::SQLITE_CANTOPEN)?;
    // SQLite 持有已注册结构的地址；复制内置 Unix VFS，不修改其全局函数或默认选择。
    unsafe {
        let unix = ffi::sqlite3_vfs_find(c"unix".as_ptr());
        if unix.is_null() {
            return Err(ffi::SQLITE_CANTOPEN);
        }
        let mut vfs = *unix;
        vfs.pNext = ptr::null_mut();
        vfs.zName = name.as_ptr();
        vfs.xFullPathname = Some(full_pathname);
        if diagnostic {
            vfs.xOpen = Some(open_read_only);
            vfs.xDelete = Some(reject_delete);
        }
        let vfs = Box::new(UnsafeCell::new(vfs));
        let registered = vfs.get();
        match ffi::sqlite3_vfs_register(registered, 0) {
            ffi::SQLITE_OK => Ok(RegisteredVfs { _vfs: vfs }),
            error => Err(error),
        }
    }
}

// 函数签名由 SQLite xFullPathname ABI 固定，必须先检查裸缓冲区参数。
unsafe extern "C" fn full_pathname(_: *mut ffi::sqlite3_vfs, name: *const c_char, size: c_int, output: *mut c_char) -> c_int {
    if name.is_null() || output.is_null() || size <= 0 {
        return ffi::SQLITE_CANTOPEN;
    }
    // SQLite 提供 NUL 结尾的输入及独立输出缓冲；OPENING 的借用持续到同步打开结束。
    OPENING
        .try_with(|expected| unsafe {
            let expected = expected.get();
            // 空线程局部值表示本次不是由固定目录打开，不能让 SQLite 接受外部路径。
            if expected.is_null() {
                return ffi::SQLITE_CANTOPEN;
            }
            let source = CStr::from_ptr(name);
            let input = source.to_bytes_with_nul();
            if input != CStr::from_ptr(expected).to_bytes_with_nul() || input.len() > size as usize {
                return ffi::SQLITE_CANTOPEN;
            }
            if let Err(code) = checked_leaf(source) {
                return code;
            }
            ptr::copy_nonoverlapping(name, output, input.len());
            ffi::SQLITE_OK
        })
        .unwrap_or(ffi::SQLITE_CANTOPEN)
}

fn checked_leaf(source: &CStr) -> Result<(), c_int> {
    // 只允许 procfs 目录锚点本身是链接；末级仍拒绝链接，Unix xOpen 也带 O_NOFOLLOW。
    match lstat(source) {
        Ok(file) if FileType::from_raw_mode(file.st_mode) == FileType::Symlink => Err(ffi::SQLITE_CANTOPEN_SYMLINK),
        Ok(_) | Err(Errno::NOENT) => Ok(()),
        Err(_) => Err(ffi::SQLITE_CANTOPEN),
    }
}

// xOpen 的五个参数由 SQLite 所有；原样转交输出结构和实际打开标志的指针。
unsafe extern "C" fn open_read_only(
    vfs: *mut ffi::sqlite3_vfs,
    name: ffi::sqlite3_filename,
    file: *mut ffi::sqlite3_file,
    mut flags: c_int,
    output_flags: *mut c_int,
) -> c_int {
    // SQLite 即使主库只读也默认用 READWRITE|CREATE 打开 WAL；诊断不能创建或改写它。
    if flags & ffi::SQLITE_OPEN_WAL != 0 {
        flags = (flags & !(ffi::SQLITE_OPEN_READWRITE | ffi::SQLITE_OPEN_CREATE)) | ffi::SQLITE_OPEN_READONLY;
    } else if !name.is_null() && flags & ffi::SQLITE_OPEN_READWRITE != 0 {
        return ffi::SQLITE_READONLY;
    }
    // 匿名临时文件不属于原卷上的主库或日志，仍交给原 Unix VFS。
    let unix = unsafe { ffi::sqlite3_vfs_find(c"unix".as_ptr()) };
    if unix.is_null() {
        return ffi::SQLITE_CANTOPEN;
    }
    unsafe { (*unix).xOpen.map_or(ffi::SQLITE_CANTOPEN, |callback| callback(vfs, name, file, flags, output_flags)) }
}

// VFS 上的只读保护也要覆盖主库之外的文件删除。
unsafe extern "C" fn reject_delete(_: *mut ffi::sqlite3_vfs, _: *const c_char, _: c_int) -> c_int {
    ffi::SQLITE_READONLY
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::config::DATABASE_FILE;
    use std::{error::Error, fs};

    #[test]
    fn sqlite_wal_stays_on_the_checked_directory_after_replacement() -> Result<(), Box<dyn Error>> {
        let home = tempfile::tempdir()?;
        let active = home.path().join("active");
        let original = home.path().join("original");
        fs::create_dir(&active)?;
        let directory = File::open(&active)?;
        let moved = fs::rename(&active, &original);
        moved.map_err(|error| io::Error::new(error.kind(), format!("移动已固定的夹具目录：{error}")))?;
        fs::create_dir(&active)?;
        let unrelated = Connection::open(active.join(DATABASE_FILE))?;
        unrelated.execute_batch("CREATE TABLE unrelated (value); INSERT INTO unrelated VALUES (42);")?;
        super::super::connection::close_file(unrelated)?;
        let unrelated_bytes = fs::read(active.join(DATABASE_FILE))?;

        let first = Directory::pin(&directory)?;
        // 替换发生以后才打开连接；路径解析必须继续使用之前的目录句柄。
        let name = DATABASE_FILE.as_ref();
        let flags = OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_READ_WRITE;
        let writer = first.open_vfs(name, flags, false)?;
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE witness (value); INSERT INTO witness VALUES (13);")?;
        let another = Directory::pin(&File::open(&original)?)?;
        let reader = another.open_vfs(name, OpenFlags::SQLITE_OPEN_READ_ONLY, true)?;
        let value: i32 = reader.query_row("SELECT value FROM witness", [], |row| row.get(0))?;
        assert_eq!(value, 13);
        super::super::connection::close_file(reader)?;
        assert!(original.join("ssmt4.sqlite3-wal").is_file());
        assert!(original.join("ssmt4.sqlite3-shm").is_file());
        super::super::connection::close_file(writer)?;
        let after = fs::read(active.join(DATABASE_FILE))?;
        assert_eq!(after, unrelated_bytes);
        assert_eq!(fs::read_dir(&active)?.count(), 1);
        Ok(())
    }

    #[test]
    fn business_snapshot_reads_a_clean_wal_database_without_existing_sidecars() -> Result<(), Box<dyn Error>> {
        use super::super::{Database, open_snapshot_in};
        let storage = tempfile::tempdir()?;
        let path = storage.path().join(DATABASE_FILE);
        let writer = Connection::open(&path)?;
        writer.execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE witness (value); INSERT INTO witness VALUES (13);")?;
        // 正常关闭后清除 WAL/SHM，才能证明诊断不会为干净主库创建它们。
        super::super::connection::close_file(writer)?;
        let original = fs::read(&path)?;
        assert_eq!(fs::read_dir(storage.path())?.count(), 1);

        // 诊断允许由于缺少共享索引而失败，正常业务只读快照仍可用。
        let directory = File::open(storage.path())?;
        let diagnostic = Database::open_reading(&directory, true)?;
        let query = "SELECT value FROM witness";
        assert!(diagnostic.read_connection()?.query_row(query, [], |row| row.get::<_, i32>(0)).is_err());
        diagnostic.shutdown()?;
        assert_eq!(fs::read_dir(storage.path())?.count(), 1);

        let reader = open_snapshot_in(&directory, DATABASE_FILE.as_ref())?;
        let value: i32 = reader.query_row(query, [], |row| row.get(0))?;
        assert_eq!(value, 13);
        drop(reader);
        let after = fs::read(&path)?;
        assert_eq!(after, original);
        Ok(())
    }
}
