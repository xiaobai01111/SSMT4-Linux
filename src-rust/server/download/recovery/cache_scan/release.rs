//! 清理使用运行中的下载日志锁。外部目标上的暂存只交付已登记的 data 叶。

use super::super::{TRANSFER_SHARDS, cache_transfer_shard};
use super::{Record, Stage, TaskId, cache, cache_scan, reconcile};
use crate::UiIssue;
use crate::server::{
    cache_management::{Inventory, Observation, Release},
    download::DownloadManager,
};
use std::{
    fs::File,
    io,
    path::Path,
    sync::{Mutex, MutexGuard, TryLockError},
};

impl DownloadManager {
    pub(crate) fn with_cache_transfer<T>(&self, root: &Path, id: i64, action: impl FnOnce() -> io::Result<T>) -> io::Result<T> {
        // 借运行中的同一个 Store，不能另起日志或争抢宿主持有的跨进程锁。
        let journal = self.scheduler.journal()?;
        if root != journal.journal.root {
            return Err(wrong_root());
        }
        // 复用正文检查点、重试和暂停共用的分片锁，避免阻塞其他分片的传输。
        let _guard = try_task_gate(journal.task_gate(TaskId(id)))?;
        // 闭包直到解除目录项后才返回，检查和解绑之间不会放行同一分片写入。
        action()
    }

    pub(crate) fn with_cache_transfers<T>(
        &self,
        root: &Path,
        members: impl Iterator<Item = io::Result<i64>>,
        action: impl FnOnce() -> io::Result<T>,
    ) -> io::Result<T> {
        let mut shards = [false; TRANSFER_SHARDS];
        for id in members {
            shards[cache_transfer_shard(id?)] = true;
        }
        // 没有传输成员的归档叶不依赖下载日志，避免引入不相关的目录租约。
        if !shards.contains(&true) {
            return action();
        }
        let journal = self.scheduler.journal()?;
        if root != journal.journal.root {
            return Err(wrong_root());
        }
        // 同一分片只取一次，所有租约直到这批叶实际解绑后才释放。
        let mut guards = [const { None }; TRANSFER_SHARDS];
        // 按分片号取锁；中途遇忙时已取得的租约随数组释放。
        for (shard, needed) in shards.into_iter().enumerate() {
            if needed {
                guards[shard] = Some(try_task_gate(&journal.journal.tasks[shard])?);
            }
        }
        action()
    }
}

fn wrong_root() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, UiIssue::new("cache.reason.downloadRootMismatch", "缓存目录不属于运行中的下载服务"))
}

fn try_task_gate(gate: &Mutex<()>) -> io::Result<MutexGuard<'_, ()>> {
    // 正文写入持锁是暂时跳过；锁已中毒则保留不同的业务诊断。
    gate.try_lock().map_err(|error| match error {
        TryLockError::WouldBlock => {
            io::Error::new(io::ErrorKind::WouldBlock, UiIssue::new("cache.reason.downloadLogInUse", "下载日志仍被业务使用"))
        }
        TryLockError::Poisoned(_) => io::Error::other(UiIssue::new("cache.reason.downloadLockInvalid", "下载日志锁已失效")),
    })
}

pub(crate) fn cache_release(manager: &DownloadManager, root: &Path, request: &Release<'_>) -> io::Result<bool> {
    // 调用方只提供上次快照的任务号，日志锁和实时权属证明都从业务侧获得。
    let id = request.expected.claim.owner.task.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, UiIssue::new("cache.reason.downloadTaskMissing", "下载清理缺少任务号"))
    })?;
    manager.with_cache_transfer(root, id, || release_task(root, id, request))
}

fn release_task(root: &Path, id: i64, request: &Release<'_>) -> io::Result<bool> {
    // 激活数据位置先于 ENOENT 复核，换盘不应误报为选中的单个文件消失。
    let mut found = request.inventory(root)?;
    let task = match cache::open_task(root, id) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    let Some((parent, held)) = pin_leaf(task, request.expected, TaskId(id))? else {
        return Ok(false);
    };
    // 重新盘点同一任务。正在发布、当前重试和普通下载的成品全由原判定保护。
    cache_scan(root, id, &mut found)?;
    let fresh = request.find(&found)?;
    unreferenced_layout(fresh, &found)?;
    // 共用执行器还要比对固定描述符与刚盘点的完整身份，并执行安全解绑。
    request.unlink(fresh, &parent, &held)
}

fn pin_leaf((path, directory): (std::path::PathBuf, File), item: &Observation, task: TaskId) -> io::Result<Option<(File, File)>> {
    // 缓存卷的回执在数字任务目录下，外部数据只能按日志原始父目录定位。
    if item.path.parent() != Some(path.as_path()) {
        return pin_data(item, &path, task);
    }
    let name = item
        .path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, UiIssue::new("cache.reason.downloadLeafMissing", "下载缓存缺少叶名")))?;
    Ok(cache::open_record(&directory, name)?.map(|held| (directory, held)))
}

fn pin_data(item: &Observation, path: &Path, task: TaskId) -> io::Result<Option<(File, File)>> {
    // 目标盘本身可独立挂载，只允许走传输账本中的父身份和暂存身份。
    let record = Record::load_committed(path, task)?.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, UiIssue::new("cache.reason.stagingReceiptMissing", "下载暂存缺少原传输回执"))
    })?;
    let saved = record.stage.as_ref().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, UiIssue::new("cache.reason.stagingGenerationChanged", "下载暂存代已变化"))
    })?;
    // 只接受原暂存代的 data 叶，同目录的其他文件不继承它的授权。
    if item.path != record.path.with_file_name(&saved.name).join("data") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            UiIssue::new("cache.reason.stagingPathMismatch", "下载暂存路径与原回执不符"),
        ));
    }
    let target = reconcile::anchor(&record)?;
    // 原目标只作父目录锚点。即使最终名已有用户文件，也不打开其正文用于解绑。
    let Some(stage) = Stage::pin_for_cleanup(&target, &saved.name, (saved.directory, saved.data))? else {
        return Ok(None);
    };
    Ok(Some((stage.cleanup_parent(&target)?.try_clone()?, stage.file().try_clone()?)))
}

fn unreferenced_layout(fresh: &Observation, found: &Inventory) -> io::Result<()> {
    let Some(generation) = fresh.path.file_stem().and_then(|name| name.to_str()).and_then(|name| name.strip_prefix("layout-")) else {
        return Ok(());
    };
    // 布局是同代块回执的根证明。只以本轮程序已核验的块作为依赖，名字前缀本身不认领文件。
    let prefix = format!("block-{generation}-");
    // 同一任务才可能拥有这代的布局。兄弟任务即使代号相同也无关。
    let referenced = found.entries.iter().any(|entry| {
        entry.path.parent() == fresh.path.parent()
            && entry.path.file_name().and_then(|name| name.to_str()).is_some_and(|name| name.starts_with(&prefix))
    });
    if referenced {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            UiIssue::new("cache.reason.blockLayoutReferenced", "分块布局仍用于同代回执，请先回收这些回执"),
        ));
    }
    Ok(())
}
