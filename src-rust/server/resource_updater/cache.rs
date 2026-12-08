//! 资源恢复记录以目录锁为边界。只读单个、私有的普通文件，不跟随链接或跨挂载。

use super::invalid;
use crate::server::{filesystem::descriptor, task_cache::open_business_path};
use rustix::fs::{AtFlags, Mode, OFlags, ResolveFlags, openat2, statat, unlinkat};
use std::{
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
};

// 发布各阶段使用不同目录名，以区分旧正文和可重放的完整候选。
pub(super) const GAME_READY: &str = ".game-ready";
pub(super) const GAME_DONE: &str = ".game-done";
pub(super) const GAME_STAGE: &str = ".game-stage";
pub(super) const RESTORE: &str = "restore.json";
pub(super) const PUBLICATION: &str = "publication.json";
const LOCAL: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_XDEV).union(ResolveFlags::BENEATH);

// 可选恢复区不在迁移预检时创建；权限错误或重定向不能解释成「没有恢复任务」。
pub(super) fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn recovery_dir(data: &File) -> io::Result<Option<File>> {
    let flags = OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let dir = openat2(data, "cache/resource", flags, Mode::empty(), LOCAL);
    optional(dir.map(File::from).map_err(io::Error::from))
}

pub(in crate::server) fn metadata_pending(data: &File) -> io::Result<bool> {
    let Some(cache) = recovery_dir(data)? else { return Ok(false) };
    for name in [PUBLICATION, GAME_READY, GAME_DONE, RESTORE] {
        if occupied(&cache, name)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 复制数据目录会改变 inode，不能在未完成的游戏发布或整树恢复期间切换布局。
pub(crate) fn check_relocation(old_data: &Path) -> io::Result<()> {
    let Some(data) = optional(open_business_path(old_data))? else {
        return Ok(());
    };
    let Some(cache) = recovery_dir(&data)? else {
        return Ok(());
    };
    // 只检查目录项，不打开恢复点；即便同名记录已损坏，也不能在迁移时悄悄丢掉它。
    for name in [GAME_READY, GAME_DONE, RESTORE] {
        if occupied(&cache, name)? {
            return Err(io::Error::other(format!("请先在原数据目录完成资源恢复：{name}")));
        }
    }
    Ok(())
}

pub(super) fn occupied(dir: &File, name: &str) -> io::Result<bool> {
    // 即使文件不合法，保留名被占据也可能阻塞原恢复流程。
    let entry = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW);
    Ok(optional(entry.map_err(io::Error::from))?.is_some())
}

// 组或其他用户可写的正文并不受资源锁保护；硬链接也可能在缓存区之外被改写。
fn private_record(meta: &Metadata) -> bool {
    meta.is_file() && meta.nlink() == 1 && meta.uid() == rustix::process::geteuid().as_raw() && meta.mode() & 0o022 == 0
}

/// 先以 O_PATH 固定身份，验证类型、归属和上限后才用可读模式打开，避免读到设备或 FIFO。
pub(super) fn open_record(dir: &File, name: &str, max: u64) -> io::Result<Option<File>> {
    let path = Path::new(name);
    if path.file_name() != Some(path.as_os_str()) {
        return Err(invalid("资源缓存记录必须是单一文件名"));
    }
    let Some(pinned) = optional(pin(dir, path))? else {
        return Ok(None);
    };
    let meta = pinned.metadata()?;
    if !private_record(&meta) || meta.len() > max {
        return Err(invalid(format!("资源缓存记录 {name} 的类型、权限或长度不合法")));
    }
    // 通过已验证的句柄重开；原名随后被替换，也不会改变交给读取方的对象。
    let reader = File::open(descriptor(&pinned))?;
    Ok(Some(reader))
}

pub(super) fn pin(dir: &File, path: &Path) -> io::Result<File> {
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    Ok(openat2(dir, path, flags, Mode::empty(), LOCAL)?.into())
}

/// 锁内清理可重试：文件已经缺失视为完成，实际解绑后须同步父目录。
pub(super) fn remove_record(dir: &File, name: &str) -> io::Result<()> {
    if open_record(dir, name, u64::MAX)?.is_some() {
        unlinkat(dir, name, AtFlags::empty())?;
        dir.sync_all()?;
    }
    Ok(())
}

pub(super) fn remove_opened(dir: &File, name: &str, file: &File) -> io::Result<bool> {
    // 调用者持有资源锁。重查目录项，避免清理操作改动后来放入的同名文件。
    let Some(named) = open_record(dir, name, u64::MAX)? else {
        return Ok(true);
    };
    let (actual, expected) = (named.metadata()?, file.metadata()?);
    if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino()) {
        return Ok(false);
    }
    unlinkat(dir, name, AtFlags::empty())?;
    dir.sync_all()?;
    Ok(true)
}

#[cfg(test)]
#[test]
fn relocating_never_creates_cache_and_blocks_outstanding_inode_leases() -> io::Result<()> {
    use std::{fs, os::unix::fs::symlink};
    let data = tempfile::tempdir()?;
    check_relocation(data.path())?;
    assert_eq!(fs::read_dir(data.path())?.count(), 0);
    let records = data.path().join("cache/resource");
    fs::create_dir_all(&records)?;
    for marker in [GAME_DONE, GAME_READY, RESTORE] {
        let path = records.join(marker);
        symlink("missing-target", &path)?;
        // 缺目标的链接也占用恢复名；检查不得消费日志或跟随链接。
        assert!(check_relocation(data.path()).is_err());
        assert!(path.symlink_metadata()?.is_symlink());
        fs::remove_file(path)?;
    }
    // 首次初始化候选以内容而非 inode 识别，正常复制可保留它，不应阻断迁移。
    fs::write(records.join("bootstrap-index.toml"), b"version=1")?;
    check_relocation(data.path())
}
