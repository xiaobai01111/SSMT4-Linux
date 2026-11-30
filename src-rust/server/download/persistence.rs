//! 服务保有任务缓存租约，任务只保有当前代号。短锁保护登记和持久写入的顺序。

use super::ChunkManifest;
use super::recovery::{Block, Change, Generation, PreparedPublication, RangeLayout, ResumeFile, RetryState, TransferJournal};
use super::service_lock::ServiceLock;
use super::storage::Stage;
use super::task::locked;
use super::transport::{RangeResume, Representation, RetryBudget};
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

/// 只有持有独占服务锁的队列可以写任务日志，关闭后不再接受持久操作。
pub(super) struct Store {
    // 所有工人退出后才能释放独占租约；只读快照不依赖文件句柄。
    handle: Mutex<Option<(TransferJournal, ServiceLock)>>,
    // 测试用独立任务根，执行与生产环境相同的文件协议。
    #[cfg(test)]
    _temporary: Option<tempfile::TempDir>,
}

impl Store {
    pub(super) fn durable(root: &Path, lock: ServiceLock, database: Option<PathBuf>) -> io::Result<Self> {
        let journal = TransferJournal::with_database(root.to_owned(), database);
        Ok(Self {
            handle: Mutex::new(Some((journal, lock))),
            #[cfg(test)]
            _temporary: None,
        })
    }

    #[cfg(test)]
    pub(super) fn temporary() -> io::Result<Self> {
        let directory = tempfile::tempdir()?;
        let parent = File::open(directory.path())?;
        let ownership = ServiceLock::acquire(&parent)?;
        let store = Self::durable(directory.path(), ownership, None)?;
        Ok(Self { _temporary: Some(directory), ..store })
    }

    pub(super) fn share(&self) -> io::Result<TransferJournal> {
        // 短暂的克隆只供应当前工人或控制请求，不改变服务停机顺序。
        let opened = locked(&self.handle).as_ref().map(|(database, _)| database.clone());
        opened.ok_or_else(|| io::Error::other("持久任务日志已经关闭"))
    }

    pub(super) fn shutdown(&self) -> io::Result<()> {
        // 关闭入口幂等。调用者已经 join 后台调度器及所有文件工人。
        let opened = locked(&self.handle).take();
        opened.map_or(Ok(()), |(database, _ownership)| database.shutdown())
    }

    /// 回调持有可关闭的 Store，不会延长底层独占租约的寿命。
    pub(super) fn retries(self: &Arc<Self>, generation: &Arc<Mutex<Generation>>, snapshot: RetryState) -> io::Result<RetryBudget> {
        let store = Arc::clone(self);
        let key = Arc::clone(generation);
        let task = locked(generation).task;
        let parent = self.share()?.parent_id(task);
        // 快照来自预算锁；提交时再读取当前代，避免暂存切换把重试写回旧代。
        RetryBudget::persisted(snapshot, move |next| {
            let db = store.share()?;
            let current = locked(&key);
            db.save_retry(*current, next)
        })
        .map(|retry| retry.identify(parent, task.0))
    }
}

/// 数据账本由活动工人独占；Key 短锁只覆盖可与控制调用竞争的持久代号。
#[derive(Clone, Copy)]
pub(super) struct RunJournal<'a> {
    store: &'a TransferJournal,
    generation: &'a Mutex<Generation>,
}

impl<'a> RunJournal<'a> {
    pub(super) fn new(store: &'a TransferJournal, generation: &'a Mutex<Generation>) -> Self {
        Self { store, generation }
    }

    pub(super) fn bind(self, stage: &Stage) -> io::Result<()> {
        // 分配和目录 fsync 发生在此方法之外，避免延长控制线程等待。
        let mut key = locked(self.generation);
        *key = self.store.register_stage(*key, stage)?;
        Ok(())
    }

    pub(super) fn begin(self, repr: &Representation, manifest: Option<&ChunkManifest>) -> io::Result<()> {
        if !repr.ranges {
            return Ok(());
        }
        let layout = layout(repr)?;
        let key = *locked(self.generation);
        self.store.begin_ranges(key, (&layout, manifest))
    }

    pub(super) fn checkpoint(self, file: &File, block: Block<'_>) -> io::Result<bool> {
        // 写入线程独占本代期间 key 不变。同步阶段不持短锁，仍可响应用户控制。
        let key = *locked(self.generation);
        self.store.checkpoint(key, file, block)
    }

    pub(super) fn resume(self, input: ResumeFile<'_>) -> io::Result<Option<RangeResume>> {
        let key = *locked(self.generation);
        // 检查点读回可能撤销损坏的行，网络只看到这次读回后的有效集合。
        let valid = self.store.resume(key, input)?;
        valid.map(transport_resume).transpose()
    }

    /// 控制锁内只切换小型状态记录，正文同步和计算摘要已在锁外完成。
    pub(super) fn phase(self, change: Change<'_>) -> io::Result<()> {
        let key = locked(self.generation);
        self.store.set_phase(*key, change)
    }

    pub(super) fn record_eof(self, file: &File, length: u64) -> io::Result<()> {
        let key = *locked(self.generation);
        self.store.record_eof(key, file, length)
    }

    /// 只有数据已同步且核过 inode 的证明才能先于 rename 登记发布意图。
    pub(super) fn begin_publication(self, proof: PreparedPublication) -> io::Result<()> {
        let key = *locked(self.generation);
        self.store.begin_publication(key, proof)
    }

    pub(super) fn complete_publication(self, file: &File) -> io::Result<()> {
        let key = *locked(self.generation);
        self.store.remember_member(key.task, file)?;
        self.store.complete_publication(key)
    }
}

// 只有精确的表示长度和有界块宽可以登记恢复布局。
fn layout(repr: &Representation) -> io::Result<RangeLayout> {
    let length = repr.length.ok_or_else(|| io::Error::other("Range 缺少总长"))?;
    let width = u32::try_from(repr.chunk_size).map_err(io::Error::other)?;
    Ok(RangeLayout {
        source_index: i64::try_from(repr.source_index).map_err(io::Error::other)?,
        final_url: repr.final_url.as_str().to_owned(),
        strong_etag: repr.strong_etag.clone(),
        length,
        chunk_size: width,
    })
}

/// 网络用半开区间。最终地址和原始来源已经过恢复层的校验。
pub(super) fn transport_resume(saved: super::recovery::RangeResume) -> io::Result<RangeResume> {
    let chunks = saved.confirmed.into_iter().map(|span| (span.start, span.end));
    let final_url = url::Url::parse(&saved.layout.final_url).map_err(io::Error::other)?;
    Ok(RangeResume {
        representation: Representation {
            source_index: usize::try_from(saved.layout.source_index).map_err(io::Error::other)?,
            final_url,
            length: Some(saved.layout.length),
            strong_etag: saved.layout.strong_etag,
            ranges: true,
            chunk_size: saved.layout.chunk_size as usize,
        },
        confirmed: chunks.collect(),
    })
}
