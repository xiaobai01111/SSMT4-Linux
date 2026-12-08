//! 首次写事务可能回放热日志；先核验同一现场，不让拒绝启动本身消费原件。

mod locked;

use super::{DATABASE_FILE, DatabaseError, DatabaseResult, Directory, connection, verify_snapshot};
use crate::server::filesystem::{FileMark, leaf_mark};
use rusqlite::{Connection, ErrorCode, OpenFlags};
use rustix::fs::{Mode, OFlags, openat};
use std::{
    error::Error,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::Path,
};

const WAL: &str = "ssmt4.sqlite3-wal";
const JOURNAL: &str = "ssmt4.sqlite3-journal";

fn changed() -> DatabaseError {
    DatabaseError::new("核验启动现场", "数据库或日志在核验期间改变；未授权回放")
}

fn check_view(db: &mut Connection) -> DatabaseResult<()> {
    db.pragma_update(None, "trusted_schema", false)?;
    let tx = db.transaction()?;
    verify_snapshot(&tx)?;
    // 结束试读不会提交；调用者检查关闭结果后才决定能否使用原连接。
    let rollback = tx.rollback();
    rollback.map_err(Into::into)
}

fn needs_private_replay(error: &DatabaseError) -> bool {
    // 只读 VFS 无法消费热回滚日志。其它诊断（包括损坏）直接拒绝启动。
    let mut cause = error.source();
    while let Some(err) = cause {
        if let Some(code) = err.downcast_ref::<rusqlite::Error>().and_then(rusqlite::Error::sqlite_error_code) {
            return matches!(code, ErrorCode::ReadOnly | ErrorCode::CannotOpen);
        }
        cause = err.source();
    }
    false
}

type Group = [Option<FileMark>; 3];

fn group(dir: &File) -> io::Result<Group> {
    let wal = leaf_mark(dir, WAL.as_ref())?;
    let journal = leaf_mark(dir, JOURNAL.as_ref())?;
    let main = if wal.is_some() || journal.is_some() { leaf_mark(dir, DATABASE_FILE.as_ref())? } else { None };
    Ok([main, wal, journal])
}

struct Scene<'a> {
    root: &'a File,
    before: Group,
}

impl Scene<'_> {
    // 无日志时无需建立 SQLite 快照；存在日志时，主文件缺失也算现场异常。
    fn has_logs(&self) -> bool {
        self.before[1..].iter().any(Option::is_some)
    }

    fn ordinary_files(&self) -> bool {
        // 复制前拒绝非普通文件和多重链接，不以试放结果代替文件身份门禁。
        self.before[0].is_some() && self.before.iter().flatten().all(|file| !file.directory && file.ordinary_leaf())
    }

    fn unchanged(&self) -> DatabaseResult<()> {
        if group(self.root)? != self.before {
            return Err(changed());
        }
        Ok(())
    }

    fn replay_privately(&self, main: &locked::Main<'_>) -> DatabaseResult<()> {
        // 等到 SQLite 独占原件之后再核对一次身份；等待锁期间的提交不能当作同一现场。
        self.unchanged()?;
        let stage = tempfile::Builder::new().permissions(std::fs::Permissions::from_mode(0o700)).tempdir()?;
        let path = stage.path();
        let mut copy = stage_file(&path.join(DATABASE_FILE))?;
        main.copy_to(&mut copy)?;
        drop(copy);
        // 回放连接另行打开副本；日志需使用 SQLite 在同一目录查找的原名。
        for (name, expected) in [WAL, JOURNAL].into_iter().zip(&self.before[1..]) {
            if let Some(mark) = expected {
                copy_log(self.root, (name, mark), path)?;
            }
        }
        let private = Directory::pin(&File::open(path)?)?;
        let mut replay = private.open_vfs(DATABASE_FILE.as_ref(), OpenFlags::SQLITE_OPEN_READ_WRITE, false)?;
        check_view(&mut replay)?;
        connection::close_file(replay)?;
        self.unchanged()
    }
}

pub(super) fn check(directory: &Directory, writer: &mut Connection) -> DatabaseResult<()> {
    let root = directory.file();
    let scene = Scene { root, before: group(root)? };
    if !scene.has_logs() {
        return Ok(());
    }
    if !scene.ordinary_files() {
        return Err(changed());
    }
    let mut reader = connection::open_reader(directory, DATABASE_FILE.as_ref(), true)?;
    // 私有回放以前必须关闭原件的只读连接，只有写连接持有原件文件锁。
    let view = check_view(&mut reader);
    connection::close_file(reader)?;
    match view {
        Ok(()) => scene.unchanged(),
        // 活动写者不能被复制。独占原件时只读字节，回放只发生在私有目录。
        Err(error) if needs_private_replay(&error) => locked::with_original(writer, |main| scene.replay_privately(main)),
        Err(error) => Err(error),
    }
}

fn stage_file(path: &Path) -> DatabaseResult<File> {
    // 新建文件并限制权限；不能复用已经存在的同名文件。
    let opened = OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(path);
    opened.map_err(Into::into)
}

fn copy_log(directory: &File, (name, expected): (&str, &FileMark), stage: &Path) -> DatabaseResult<()> {
    let fd = openat(directory, name, OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK, Mode::empty())
        .map_err(io::Error::from)?;
    let mut source = File::from(fd);
    // 打开后比对标记，避免前一次目录观察与实际复制的 inode 不同。
    if FileMark::capture(&source)? != *expected {
        return Err(changed());
    }
    let mut copy = stage_file(&stage.join(name))?;
    let bytes = io::copy(&mut source, &mut copy)?;
    // 普通 WAL 不能按回滚日志尾标解释，不在复制后读取它的内容。
    if name == JOURNAL && bytes >= 16 {
        return check_journal_tail(&mut copy);
    }
    Ok(())
}

fn check_journal_tail(copy: &mut File) -> DatabaseResult<()> {
    // SQLite 的多库事务尾标可引用原卷上的 super-journal，不能在另一目录单库试放。
    let mut tail = [0; 8];
    copy.seek(SeekFrom::End(-8))?;
    copy.read_exact(&mut tail)?;
    if tail == [0xd9, 0xd5, 0x05, 0xf9, 0x20, 0xa1, 0x63, 0xd7] {
        return Err(DatabaseError::new("核验回滚日志", "无法独立核验跨库事务；原件已保留"));
    }
    Ok(())
}
