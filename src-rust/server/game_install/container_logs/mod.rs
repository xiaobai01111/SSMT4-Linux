//! 向导正文可能包含账号、路径或令牌，默认丢弃；只有显式请求才保留原始字节。
//! 已有私有文件仍可定位，正文不并入会话日志或 IPC。

mod capture;
#[cfg(test)]
mod tests;

use crate::server::{
    filesystem::{fixed_logs_path, open_fixed_logs_dir},
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use serde::Serialize;
use std::{
    ffi::OsStr,
    fs::{File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    process::{Command, ExitStatus},
};

const GROUP: &str = "Game";
const OUTPUT: &str = "container.log";
// 两种标准流合计只保留最初 4 MiB；
// 不滚动创建更多文件或重复尝试。
const LIMIT: usize = 4 * 1024 * 1024;
const POLICY: ResolveFlags = ResolveFlags::NO_SYMLINKS.union(ResolveFlags::NO_XDEV).union(ResolveFlags::BENEATH);

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Location {
    pub(crate) directory: PathBuf,
    pub(crate) available: bool,
}

fn denied() -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, "容器日志位置、所有者或权限异常")
}

fn require_mode(meta: &Metadata, mask: u32) -> io::Result<()> {
    if meta.uid() != rustix::process::geteuid().as_raw() || meta.mode() & mask != 0 {
        return Err(denied());
    }
    Ok(())
}

fn validate_task_id(id: i64) -> io::Result<()> {
    if id <= 0 {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "容器日志任务编号无效"));
    }
    Ok(())
}

// 固定日志根下禁止跨挂载点，
// 拒绝链接、他人可写或不私密的任务目录。
fn task(root: &File, id: i64, create: bool) -> io::Result<File> {
    validate_task_id(id)?;
    require_mode(&root.metadata()?, 0o022)?;
    let child = if create { task_cache::child } else { task_cache::local_child };
    let games = child(root, OsStr::new(GROUP))?;
    require_mode(&games.metadata()?, 0o077)?;
    let dir = child(&games, OsStr::new(&id.to_string()))?;
    require_mode(&dir.metadata()?, 0o077)?;
    Ok(dir)
}

fn create_log(root: &File, id: i64) -> io::Result<File> {
    let dir = task(root, id, true)?;
    // 每个任务只确认一次向导；
    // 同名旧正文（即使普通文件）也绝不追加、截断或接管。
    let flags = OFlags::CREATE | OFlags::EXCL | OFlags::WRONLY | OFlags::CLOEXEC;
    let file = openat2(&dir, OUTPUT, flags, Mode::RUSR | Mode::WUSR, POLICY)?;
    dir.sync_all()?;
    Ok(file.into())
}

fn has_output(root: &File, id: i64) -> io::Result<bool> {
    let dir = task(root, id, false)?;
    // O_PATH 不激活设备，也不会阻塞在 FIFO 上；
    // 仅认可有正文的私有、独立普通文件。
    let fd = openat2(&dir, OUTPUT, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), POLICY)?;
    let meta = File::from(fd).metadata()?;
    require_mode(&meta, 0o077)?;
    if !meta.is_file() || meta.nlink() != 1 || meta.len() > LIMIT as u64 {
        return Err(denied());
    }
    Ok(meta.len() > 0)
}

pub(crate) fn location(id: i64) -> io::Result<Location> {
    validate_task_id(id)?;
    let directory = fixed_logs_path()?.join(GROUP).join(id.to_string());
    // 无输出时只报告预定位置，不为直装、静默或尚未确认的向导创建任何目录。
    let available = match open_fixed_logs_dir(false).and_then(|root| has_output(&root, id)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        result => result?,
    };
    Ok(Location { directory, available })
}

// 命令已由监督助手按冻结的运行时、介质、参数构建，日志层不解析或接收页面命令。
pub(super) fn run(id: i64, command: Command, warning: &mut Option<String>) -> io::Result<ExitStatus> {
    // 只读监督器的启动环境，页面、游戏配置及第三方脚本都不能为本次确认打开原始日志。
    let raw = std::env::var_os("SSMT4_RAW_INSTALLER_LOG").as_deref() == Some(OsStr::new("1"));
    capture::run(command, raw.then_some(|| create_log(&open_fixed_logs_dir(true)?, id)), warning)
}
