//! 目标始终是私有暂存目录。普通文件逐字节校验，SQLite 通过备份接口包含已提交的 WAL。

use super::{Paths, user_dir};
use crate::server::{
    database::Database,
    filesystem::{LAUNCHER_INSTALLERS, descriptor},
    game_install::uninstall::Rebind,
};
use rusqlite::{Connection, backup::Backup};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, symlink},
    path::Path,
};

// 防止路径变动时把特殊文件当作普通数据；真正读取前仍从句柄核对类型。
fn regular(path: &Path) -> io::Result<File> {
    // 非阻塞打开避免在校验前卡在管道上；NOFOLLOW 拒绝竞争换入的末级链接。
    let mut options = OpenOptions::new();
    let flags = libc::O_NOFOLLOW | libc::O_NONBLOCK;
    let reader = options.custom_flags(flags).read(true);
    let file = reader.open(path)?;
    if file.metadata()?.is_file() { Ok(file) } else { Err(io::Error::other("迁移源不是普通文件")) }
}

// 有界缓冲可处理大文件，复制后重新读取目的卷上的字节进行比对。
fn digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    crate::checksum::update(regular(path)?, &mut hash)?;
    Ok(hash.finalize().into())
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
fn database(source: &File, target: &File) -> io::Result<()> {
    let source = Database::open_read_only_in(source).map_err(io::Error::other)?;
    let mut target = Database::open_recovery_in(target).map_err(io::Error::other)?;
    {
        let backup = Backup::new(source.read_connection().map_err(io::Error::other)?, target.connection().map_err(io::Error::other)?)
            .map_err(io::Error::other)?;
        backup.run_to_completion(128, std::time::Duration::from_millis(10), None).map_err(io::Error::other)?;
    }
    // 完整性校验失败时发布尚未开始，旧库和伴随日志仍保留原位。
    let reader = target.read_connection().map_err(io::Error::other)?;
    let check: String = reader.query_row("PRAGMA integrity_check", [], |row| row.get(0)).map_err(io::Error::other)?;
    if check != "ok" {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "业务数据库副本未通过完整性校验"));
    }
    target.shutdown().map_err(io::Error::other)
}

impl Context<'_> {
    // 临时窗口锁和下载锁由新会话重新取得，不能复制旧 PID、套接字或锁 inode。
    fn skipped(&self, path: &Path, source: &Path) -> bool {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        let paths = self.paths;
        if path == self.fixed_metadata
            || path == paths.config
            || path == self.fixed_browser
            || (!self.copy_legacy_profile && path == paths.data.join("electron"))
            || (path.parent() == Some(paths.data.as_path()) && matches!(name, user_dir::LOGS | "download.lock"))
        {
            return true;
        }
        // 历次迁移的备份留在原卷；游戏树是交付物，其中同名目录绝不是迁移备份。
        if archived(name) && !path.starts_with(paths.data.join("Game")) && source.is_dir() {
            return true;
        }
        let parent = path.parent();
        if parent == Some(&paths.data.join("electron")) {
            return matches!(name, "SingletonLock" | "SingletonSocket" | "SingletonCookie" | "DevToolsActivePort");
        }
        // 伴随文件属于原库，不能覆盖刚由 SQLite 建出的目标快照。
        parent == Some(&paths.config) && matches!(name, "ssmt4.sqlite3-wal" | "ssmt4.sqlite3-shm" | "ssmt4.sqlite3-journal")
    }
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
    pub source: (&'a File, &'a File),
    pub fixed_metadata: &'a Path,
    pub fixed_locations: &'a Path,
    pub fixed_browser: &'a Path,
    pub copy_legacy_profile: bool,
    pub bodies: Rebind,
}

impl Context<'_> {
    fn directory(&mut self, source: &Path, target: &Path, logical: Option<&Path>) -> io::Result<()> {
        // 受管安装和安装包的祖先不能受宽松 umask 影响，对其他用户开放写入。
        let mode = match logical {
            None => 0o755,
            Some(path) if path.starts_with(self.paths.data.join("Game")) => 0o700,
            Some(path) if path.starts_with(self.paths.data.join(LAUNCHER_INSTALLERS)) => 0o700,
            Some(_) => 0o777,
        };
        let created = fs::DirBuilder::new().mode(mode).create(target);
        created?;
        if let Some(path) = logical
            && let Some(body) = self.bodies.source(path, &File::open(target.parent().expect("暂存子目录有父目录"))?)?
        {
            self.tree(&descriptor(&body), target, None)
        } else {
            self.tree(source, target, logical)
        }
    }

    fn entry(&mut self, source: &Path, target: &Path, logical: Option<&Path>) -> io::Result<()> {
        let kind = fs::symlink_metadata(source)?.file_type();
        if kind.is_dir() {
            let pinned = OpenOptions::new().read(true).custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(source)?;
            return self.directory(&descriptor(&pinned), target, logical);
        }
        // 保留链接原文，不沿配置文件或 Chromium 缓存中的链接读取外部内容。
        if kind.is_symlink() {
            return symlink(fs::read_link(source)?, target);
        }
        if !kind.is_file() {
            return Err(io::Error::other(format!("无法迁移特殊文件 {}", source.display())));
        }
        if logical.is_some_and(|path| path == self.paths.config.join("ssmt4.sqlite3")) {
            return self.database_entry(target);
        }
        file(source, target)
    }

    fn database_entry(&self, target: &Path) -> io::Result<()> {
        // 备份接口允许写入已有数据库，先独占创建目标，确保不会接管旧副本或链接。
        let saved = new_file(target)?;
        let parent = File::open(target.parent().expect("暂存数据库有父目录"))?;
        database(self.source.1, &parent)?;
        drop(parent);
        saved.sync_all()
    }

    pub(super) fn root(&mut self, logical: &Path, target: &File) -> io::Result<()> {
        let root = if logical == self.paths.data { self.source.0 } else { self.source.1 };
        self.tree(&descriptor(root), &descriptor(target), Some(logical))
    }

    fn tree(&mut self, source: &Path, target: &Path, logical: Option<&Path>) -> io::Result<()> {
        // 安装内部恰好同名的存档仍须逐字节迁移，只对活动布局应用跳过规则。
        for child in fs::read_dir(source)? {
            self.copy_child(child?, target, logical)?;
        }
        let directory = File::open(target)?;
        directory.sync_all()
    }

    // 固定目录的匹配使用逻辑路径，读源和写目标使用已打开目录的路径。
    fn copy_child(&mut self, child: fs::DirEntry, target: &Path, logical: Option<&Path>) -> io::Result<()> {
        let name = child.file_name();
        let location = logical.map(|path| path.join(&name));
        if location.as_deref() == Some(self.fixed_locations) {
            return Ok(());
        }
        let from = child.path();
        if location.as_ref().is_some_and(|path| self.skipped(path, &from)) {
            return Ok(());
        }
        self.entry(&from, &target.join(name), location.as_deref())
    }
}
