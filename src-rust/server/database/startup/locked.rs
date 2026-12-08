//! SQLite 自己的 Unix 文件锁与目录锚；另开再关原主库会释放同进程的 POSIX 锁。

use super::super::{DatabaseError, DatabaseResult};
use rusqlite::{Connection, ffi};
use std::{fs::File, io::Write, ptr::NonNull};

pub(super) struct Main<'a> {
    file: NonNull<ffi::sqlite3_file>,
    methods: &'a ffi::sqlite3_io_methods,
}

fn checked(code: i32) -> DatabaseResult<()> {
    if code == ffi::SQLITE_OK { Ok(()) } else { Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into()) }
}

impl Main<'_> {
    pub(super) fn copy_to(&self, output: &mut File) -> DatabaseResult<()> {
        let mut size = 0;
        // 连接借用覆盖整个回调，主库正被独占，xRead 只读取 xFileSize 给出的区间。
        unsafe { checked((self.methods.xFileSize.unwrap())(self.file.as_ptr(), &mut size))? };
        let mut block = [0u8; 32 * 1024];
        let mut offset = 0;
        while offset < size {
            let n = (size - offset).min(block.len() as i64) as usize;
            unsafe { checked((self.methods.xRead.unwrap())(self.file.as_ptr(), block.as_mut_ptr().cast(), n as i32, offset))? };
            output.write_all(&block[..n])?;
            offset += n as i64;
        }
        Ok(())
    }
}

pub(super) fn with_original(db: &mut Connection, verify: impl FnOnce(&Main<'_>) -> DatabaseResult<()>) -> DatabaseResult<()> {
    let mut file = std::ptr::null_mut::<ffi::sqlite3_file>();
    // 只借用已打开但尚未开始读写事务的固定 Unix VFS 主文件，回调不接触此连接。
    unsafe {
        checked(ffi::sqlite3_file_control(db.handle(), c"main".as_ptr(), ffi::SQLITE_FCNTL_FILE_POINTER, (&raw mut file).cast()))?;
        let file = NonNull::new(file).ok_or_else(|| DatabaseError::new("核对事务现场", "数据库没有主文件"))?;
        let methods = &*file.as_ref().pMethods;
        let lock = methods.xLock.expect("Unix VFS xLock");
        checked(lock(file.as_ptr(), ffi::SQLITE_LOCK_SHARED))?;
        let result = checked(lock(file.as_ptr(), ffi::SQLITE_LOCK_EXCLUSIVE)).and_then(|()| {
            // 锁住已打开的 inode 不等同于原名称仍指向它，复制前必须另核对。
            let mut moved: i32 = 0;
            checked(ffi::sqlite3_file_control(db.handle(), c"main".as_ptr(), ffi::SQLITE_FCNTL_HAS_MOVED, (&raw mut moved).cast()))?;
            if moved != 0 { Err(super::changed()) } else { verify(&Main { file, methods }) }
        });
        // 成功后把共享锁交给同一连接的首个读事务。不能保留 RESERVED：它会让 SQLite 误认热日志仍有写者。
        let next = if result.is_ok() { ffi::SQLITE_LOCK_SHARED } else { ffi::SQLITE_LOCK_NONE };
        checked((methods.xUnlock.expect("Unix VFS xUnlock"))(file.as_ptr(), next))?;
        result
    }
}
