//! 组件清理同时持类别锁与任务目录锁。活动传输另由下载日志分片排除。

use super::{Component, task_cache};
use crate::server::{
    cache_management::{Observation, Release},
    download::DownloadManager,
    proton::{Kind, workspace::CacheLease},
};
use std::{
    fs::{File, TryLockError},
    io,
    path::Path,
};

pub(crate) fn cache_release(manager: &DownloadManager, root: &Path, request: &Release<'_>) -> io::Result<bool> {
    let id = request.expected.claim.owner.task.ok_or_else(changed)?;
    let Some((path, directory)) = current_task(root, id, request)? else {
        return Ok(false);
    };
    // 初次固定任务目录后才决定要取哪一类锁。执行期间继续借该目录描述符。
    let kind = category((&path, &directory), id)?;
    // 原组件发布先取类别锁再进任务日志锁。占用时立即保留，不阻塞安装者。
    let lease = CacheLease::acquire(root, kind)?;
    directory.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => io::Error::new(
            io::ErrorKind::WouldBlock,
            crate::UiIssue::new("cache.reason.componentDirectoryInUse", "组件任务目录仍被业务使用"),
        ),
        TryLockError::Error(error) => error,
    })?;
    let component = Component::from_directory((path, directory), id)?.ok_or_else(changed)?;
    if component.job.kind != kind {
        return Err(changed());
    }
    // 子传输日志可能由下载队列写入，父任务目录锁不替代下载分片锁。
    manager.with_cache_transfer(root, id, || release_leaf((&component, &lease), root, request))
}

fn current_task(root: &Path, id: i64, request: &Release<'_>) -> io::Result<Option<(std::path::PathBuf, File)>> {
    match task_cache::open_task(root, id) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // 原组件结算可先移除空任务目录。确认活动卷身份后才将其视为已缺失。
            request.inventory(root)?;
            Ok(None)
        }
        result => result.map(Some),
    }
}

fn category((path, directory): (&Path, &File), id: i64) -> io::Result<Kind> {
    // 锁前读取只用于选择互斥类别。锁内必须再从同一任务目录打开业务日志。
    let component = Component::from_directory((path.to_owned(), directory.try_clone()?), id)?.ok_or_else(changed)?;
    Ok(component.job.kind)
}

fn changed() -> io::Error {
    io::Error::other(crate::UiIssue::new("cache.reason.componentOwnershipChanged", "组件任务编号、类别或缓存归属已变化"))
}

fn release_leaf((component, lease): (&Component, &CacheLease), root: &Path, request: &Release<'_>) -> io::Result<bool> {
    // 在已取业务锁的时刻再匹配活动配置。历史库只读打开，不调用组件回放入口。
    let mut found = request.inventory(root)?;
    let (parent, name) = pin_parent(component, request.expected)?;
    let Some(held) = task_cache::open_record(&parent, name)? else {
        return Ok(false);
    };
    // 完整复核依赖终态历史、任务及传输归属，并再次计算源归档摘要。
    component.visit(root, &mut found)?;
    let fresh = request.find(&found)?;
    // 耗时归档校验后再次检查类别目录仍附着在活动根，随后才执行解绑。
    lease.attached()?;
    request.unlink(fresh, &parent, &held)
}

fn pin_parent<'a>(component: &Component, item: &'a Observation) -> io::Result<(File, &'a std::ffi::OsStr)> {
    let relative = item.path.strip_prefix(&component.workspace.path).map_err(|_| changed())?;
    let name = relative.file_name().ok_or_else(changed)?;
    let directory = relative.parent().ok_or_else(changed)?;
    // 只接受任务根的归档和已登记的单层私有下载暂存。正式库不参与定位。
    let task = &component.workspace.directory;
    let parent = if directory.as_os_str().is_empty() { task.try_clone()? } else { task_cache::local_child(task, directory.as_os_str())? };
    Ok((parent, name))
}
