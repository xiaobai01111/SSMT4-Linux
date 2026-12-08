//! 前缀路径取自已保存配置及当前登记，备份保留符号链接，重建保留原目录供恢复。

use super::options::{Launch, abs_or_empty};
use crate::server::{
    filesystem::{FileMark, descriptor},
    game_install::{guard, imports, layout, registry},
    task_cache,
};
use rusqlite::Connection;
use rustix::fs::{RenameFlags, renameat_with};
use std::{
    fs::File,
    io,
    os::{fd::AsRawFd, unix::process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::Builder;

fn lock(path: &Path, custom: bool) -> io::Result<(PathBuf, File)> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::other("前缀目录需要使用有效的绝对路径。"));
    }
    // 自定义目录可以使用链接；受管路径必须直接指向登记中的实际目录。
    let path = if custom { path.canonicalize()? } else { path.to_owned() };
    let directory = task_cache::open_business_path(&path)?;
    // 两个游戏通过不同设置引用同一目录时，仍共用这个目录的锁。
    guard::exclusive(&directory)?;
    Ok((path, directory))
}

/// 修改动作要求调用方已经获得游戏锁，以免同时卸载或切换同一安装。
pub(super) fn operate(game: (&Connection, &str), launch: &Launch, (action, expected): (&str, &Path)) -> io::Result<PathBuf> {
    let (path, custom) = selection(game, &launch.prefix, action)?;
    // 打开或改动前核对界面所确认的路径，以免另一个窗口刚保存了不同的设置。
    if path != expected {
        return Err(io::Error::other("已保存的前缀路径发生变化，请重新打开设置。"));
    }
    if action == "open-prefix" {
        return existing_path(&path);
    }
    crate::server::game_install::check_external_update_idle(game.0, game.1)?;
    let (path, directory) = lock(&path, custom)?;
    match (action, custom) {
        ("backup-prefix", _) => backup(&path, &directory),
        ("rebuild-prefix", false) => rebuild(&path, &directory),
        _ => Err(io::Error::other("只能重建受管游戏前缀。")),
    }
}

fn selection((db, game): (&Connection, &str), configured: &Path, action: &str) -> io::Result<(PathBuf, bool)> {
    let record = registry::lookup(db, game)?;
    let installed_program = record.as_ref().and_then(registry::Installed::prefix_entry).is_some();
    // 重建会搬走已签收的 C: 正文，不能像只有运行时的前缀一样重建。
    if installed_program && action == "rebuild-prefix" {
        return Err(io::Error::other("此 Wine Prefix 包含已安装的主程序，不能重建。"));
    }
    let custom = !installed_program && !configured.as_os_str().is_empty();
    let path = if custom { custom_prefix(configured)? } else { managed_prefix((db, game), record.as_ref())? };
    Ok((path, custom))
}

fn custom_prefix(configured: &Path) -> io::Result<PathBuf> {
    if !abs_or_empty(configured) {
        return Err(io::Error::other("前缀目录需要使用有效的绝对路径。"));
    }
    Ok(configured.to_owned())
}

fn managed_prefix((db, game): (&Connection, &str), record: Option<&registry::Installed>) -> io::Result<PathBuf> {
    // C: 与受管正文沿用安装收据门控，不看外部正文是否在线。
    if let Some(record) = record {
        if !record.online()? {
            return Err(io::Error::other("受管安装不可用，请检查游戏目录。"));
        }
        return Ok(layout::paths(record.job_id, &record.folder)?.prefix);
    }
    let binding = imports::lookup(db, game)?
        .filter(|binding| !binding.associated())
        .ok_or_else(|| io::Error::other("请安装或导入游戏，或设置自定义前缀。"))?;
    // Prefix 属于本地任务，不要求外盘在线，但不能打开或重建外部映射。
    task_cache::local_child(&binding.workspace()?, layout::PREFIX.as_ref())?;
    Ok(layout::paths(binding.job_id, &binding.folder)?.prefix)
}

fn existing_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_dir() {
        return Err(io::Error::other("前缀目录不存在或无法访问。"));
    }
    Ok(path.to_owned())
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent().ok_or_else(|| io::Error::other("前缀必须位于可写的父目录中。"))
}

fn backup(path: &Path, prefix: &File) -> io::Result<PathBuf> {
    check_initialized(&descriptor(prefix))?;
    let parent = parent(path)?;
    let directory = task_cache::open_business_path(parent)?;
    // 暂存和成品位于同一父目录，发布不跨文件系统，也不会覆盖上次备份。
    let staging = Builder::new().prefix(".ssmt4-prefix-backup-").tempdir_in(descriptor(&directory))?;
    let leaf = staging.path().file_name().ok_or_else(|| io::Error::other("前缀备份目录名为空。"))?;
    let staged = task_cache::local_child(&directory, leaf)?;
    copy_prefix(prefix, &staged)?;
    // 只在复制成功后发布可见的备份名；失败时临时目录由 TempDir 回收。
    let saved = leaf.to_string_lossy();
    let saved = saved.trim_start_matches(".ssmt4-");
    renameat_with(&directory, leaf, &directory, saved, RenameFlags::NOREPLACE)?;
    Ok(parent.join(saved))
}

fn copy_prefix(prefix: &File, target: &File) -> io::Result<()> {
    // 子进程 chdir 进入原 Prefix，仅将本次私有暂存目录的 FD 传给 cp。
    let mut command = Command::new("/usr/bin/cp");
    let fd = target.as_raw_fd();
    let destination = descriptor(target).join(".");
    // SAFETY: fork 后只调用 async-signal-safe 的 fcntl。父进程的 FD 标记不会改变。
    unsafe {
        command.pre_exec(move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let result = command
        .args(["-a", "--", "."])
        .arg(destination)
        .current_dir(descriptor(prefix))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    // 子进程输出可能含用户路径。这里只通过业务错误报告复制失败。
    if !result.success() {
        return Err(io::Error::other("备份前缀失败，请检查剩余磁盘空间和权限。"));
    }
    Ok(())
}

fn check_initialized(path: &Path) -> io::Result<()> {
    if path.join("drive_c").is_dir() && path.join("system.reg").is_file() {
        return Ok(());
    }
    // 自定义路径也要具备 Wine 的布局才可备份，避免将一般目录误当成前缀。
    Err(io::Error::other("前缀未初始化，无法备份。"))
}

fn rebuild(path: &Path, prefix: &File) -> io::Result<PathBuf> {
    let parent = parent(path)?;
    let directory = task_cache::open_business_path(parent)?;
    // 新目录已创建且权限为私有，交换前不会挪动原有数据。
    let staging = Builder::new().prefix("prefix-previous-").tempdir_in(descriptor(&directory))?;
    let name = path.file_name().ok_or_else(|| io::Error::other("前缀目录名为空。"))?;
    let named = task_cache::local_child(&directory, name)?;
    if FileMark::capture(&named)?.identity != FileMark::capture(prefix)?.identity {
        return Err(io::Error::other("前缀目录在重建前已被替换。"));
    }
    let saved = staging.path().file_name().ok_or_else(|| io::Error::other("前缀备份目录名为空。"))?;
    let output = parent.join(saved);
    // 原子交换后受管路径立即指向新目录，不会留下安装登记却找不到 Prefix 的间隙。
    // 两个目录项都相对于持有的父目录，避免父路径改绑时将交换重定向到其他卷。
    renameat_with(&directory, name, &directory, saved, RenameFlags::EXCHANGE)?;
    let _previous = staging.keep();
    Ok(output)
}
