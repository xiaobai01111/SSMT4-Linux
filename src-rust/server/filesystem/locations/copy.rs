//! 目标始终是私有暂存目录。普通文件逐字节校验，SQLite 通过备份接口包含已提交的 WAL。

use super::{Paths, user_dir};
use crate::server::{
    filesystem::{LAUNCHER_INSTALLERS, descriptor},
    game_install::uninstall::Rebind,
};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink},
    path::Path,
};

fn regular(path: &Path) -> io::Result<File> {
    // 打开时拒绝末级链接和阻塞设备，固定源文件的 inode 后再进行校验。
    let mut options = OpenOptions::new();
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let reader = options.custom_flags(flags).read(true);
    let file = reader.open(path)?;
    if file.metadata()?.is_file() { Ok(file) } else { Err(io::Error::other("迁移源不是普通文件")) }
}

// 有界缓冲可处理大文件，复制后重新读取目的卷上的字节进行比对。
fn digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    let mut input = regular(path)?;
    let mut buffer = [0; 65536];
    loop {
        let count = input.read(&mut buffer)?;
        if count == 0 {
            return Ok(hash.finalize().into());
        }
        hash.update(&buffer[..count]);
    }
}

/// SQLite 与普通文件均独占新名字，两个来源不能覆盖同一个目标。
fn new_file(target: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    let writer = options.create_new(true).write(true).mode(0o600);
    let created = writer.open(target);
    created.map_err(|error| io::Error::new(error.kind(), format!("无法创建迁移文件 {}：{error}", target.display())))
}

fn file(source: &Path, target: &Path) -> io::Result<()> {
    let mut input = regular(source)?;
    let mut output = new_file(target)?;
    let length = io::copy(&mut input, &mut output)?;
    if length != input.metadata()?.len() {
        return Err(io::Error::other("复制过程中源文件大小已变化"));
    }
    output.set_permissions(input.metadata()?.permissions())?;
    output.sync_all()?;
    if digest(source)? != digest(target)? {
        return Err(io::Error::other("迁移文件校验失败"));
    }
    Ok(())
}

pub(crate) fn backup_sqlite_snapshot(db: &Connection, target: &Path) -> rusqlite::Result<()> {
    db.backup(rusqlite::MAIN_DB, target, None::<fn(rusqlite::backup::Progress)>)
}

/// 主库通过只读连接备份，复制中包括已提交但仍在 WAL 的事务。
fn database(source: &Path, target: &Path) -> rusqlite::Result<()> {
    let db = Connection::open_with_flags(source, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
    backup_sqlite_snapshot(&db, target)?;
    // 完整性校验失败时发布尚未开始，旧库和伴随日志仍保留原位。
    let copy = Connection::open_with_flags(target, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let check: String = copy.query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
    if check != "ok" {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

// 临时窗口锁和下载锁由新会话重新取得，不能复制旧 PID、套接字或锁 inode。
fn skipped(path: &Path, paths: &Paths, fixed_metadata: &Path) -> bool {
    let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
    if path == fixed_metadata
        || path == paths.config
        || (path.parent() == Some(paths.data.as_path()) && matches!(name, user_dir::LOGS | "download.lock"))
    {
        return true;
    }
    // 历次迁移的备份留在原卷；游戏树是交付物，其中同名目录绝不是迁移备份。
    if archived(name) && !path.starts_with(paths.data.join("Game")) && path.is_dir() {
        return true;
    }
    let parent = path.parent();
    if parent == Some(&paths.data.join("electron")) {
        return matches!(name, "SingletonLock" | "SingletonSocket" | "SingletonCookie" | "DevToolsActivePort");
    }
    // 伴随文件属于原库，不能覆盖刚由 SQLite 建出的目标快照。
    parent == Some(&paths.config) && matches!(name, "ssmt4.sqlite3-wal" | "ssmt4.sqlite3-shm" | "ssmt4.sqlite3-journal")
}

// 归档名包含进程号、纳秒时间和重试序号；
// 仅有同一前缀的用户目录仍要完整迁移。
fn archived(name: &str) -> bool {
    let Some(body) = name.strip_prefix(".ssmt4-backup-") else {
        return false;
    };
    let fields: Vec<_> = body.splitn(4, '-').collect();
    fields.len() == 4 && fields[..3].iter().all(|field| field.parse::<u128>().is_ok())
}

pub(super) struct Context<'a> {
    pub paths: &'a Paths,
    pub fixed_metadata: &'a Path,
    pub fixed_locations: &'a Path,
    pub bodies: Rebind,
}

impl Context<'_> {
    fn directory(&mut self, source: &Path, target: &Path, layout: bool) -> io::Result<()> {
        // 受管安装和安装包的祖先不能受宽松 umask 影响，对其他用户开放写入。
        let mode = match layout {
            false => 0o755,
            true if source.starts_with(self.paths.data.join("Game")) => 0o700,
            true if source.starts_with(self.paths.data.join(LAUNCHER_INSTALLERS)) => 0o700,
            true => 0o777,
        };
        let created = fs::DirBuilder::new().mode(mode).create(target);
        created?;
        if layout && let Some(body) = self.bodies.source(source, target)? {
            // 只有从同一个已签发的 FD 复制，才能在新卷签发本体身份。树内不应用布局排除规则。
            self.tree(&descriptor(&body), target, false)
        } else {
            self.tree(source, target, layout)
        }
    }

    fn entry(&mut self, source: &Path, target: &Path, layout: bool) -> io::Result<()> {
        let kind = fs::symlink_metadata(source)?.file_type();
        if kind.is_dir() {
            return self.directory(source, target, layout);
        }
        // 保留链接原文，不沿配置文件或 Chromium 缓存中的链接读取外部内容。
        if kind.is_symlink() {
            return symlink(fs::read_link(source)?, target);
        }
        if !kind.is_file() {
            return Err(io::Error::other(format!("无法迁移特殊文件 {}", source.display())));
        }
        if layout && source == self.paths.config.join("ssmt4.sqlite3") {
            // 备份接口允许写入已有数据库，先独占创建目标，确保不会接管旧副本或链接。
            let saved = new_file(target)?;
            database(source, target).map_err(io::Error::other)?;
            return saved.sync_all();
        }
        file(source, target)
    }

    pub(super) fn tree(&mut self, source: &Path, target: &Path, layout: bool) -> io::Result<()> {
        // 只有活动布局才跳过独立迁移的子树；
        // 安装内部恰好同名的存档仍须逐字节迁移。
        for child in fs::read_dir(source)? {
            let child = child?;
            let path = child.path();
            if !layout || (path != self.fixed_locations && !skipped(&path, self.paths, self.fixed_metadata)) {
                self.entry(&path, &target.join(child.file_name()), layout)?;
            }
        }
        let directory = File::open(target)?;
        directory.sync_all()
    }
}
