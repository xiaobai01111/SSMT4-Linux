//! 协调线程消费手动和容量清理请求；各叶仍在原业务锁内重新证明可释放。
use super::{
    Observation, Release, Source, State,
    release::Journal,
    snapshot::{Item, Snapshot},
};
use crate::server::{
    download::{self, DownloadManager},
    filesystem::locations,
    game_install::service::Service,
    logging, proton, resource_updater,
};
use std::{io, path::Path, sync::Arc, time::Duration};

pub(super) struct Batch {
    // 工作线程持有这一代快照，可释放状态锁继续向界面提供查询。
    pub snapshot: Arc<Snapshot>,
    // 这里保存后端序号，路径不会经过 IPC 往返。
    pub indices: Vec<usize>,
    pub retained: bool,
    // 容量批次按确认解绑后的已分配量递减，手动批次始终处理完整选择。
    excess: Option<u64>,
}

impl Batch {
    pub(super) fn manual(snapshot: Arc<Snapshot>, mut indices: Vec<usize>, retained: bool) -> Self {
        // 所有手动入口都按正文与依赖顺序执行，逐项再核对仍在使用的回执。
        super::quota::manual_order(&snapshot, &mut indices);
        Self { snapshot, indices, retained, excess: None }
    }

    // 零字节对象同样有独立清理身份。资格取决于状态。
    pub fn safe(snapshot: Arc<Snapshot>, source: Option<Source>) -> Self {
        let indices = snapshot.scoped_items(source).filter(|(_, item)| item.state == State::Safe).map(|(index, _)| index).collect();
        Self::manual(snapshot, indices, false)
    }

    pub(super) fn capacity(snapshot: Arc<Snapshot>, limit: u64) -> Self {
        let excess = snapshot.allocated().saturating_sub(limit);
        // 恰好到达目标也不再回收零字节项目。
        let indices = if excess == 0 { Vec::new() } else { super::quota::ordered(&snapshot) };
        Self { snapshot, indices, retained: false, excess: Some(excess) }
    }

    pub fn perform(
        &self,
        services: (&DownloadManager, &Service),
        period: Duration,
        progress: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
    ) -> io::Result<()> {
        // 整次批量操作与存储布局迁移互斥，每个叶子仍各自重新确认挂载身份。
        let _lease = locations::storage_session(false)?;
        // 手动批次独立回执按完成顺序归集，仍等全部工人结束才交还布局租约。
        if self.excess.is_none() {
            return super::parallel::manual(self, (services, period), progress);
        }
        // 容量轮次按成功释放量停止，不能预先派发会超出目标的删项。
        self.process(|item| self.release(item, services, (period, None)), progress)
    }

    pub(super) fn process(
        &self,
        mut release: impl FnMut(&Item) -> io::Result<bool>,
        mut progress: impl FnMut(usize, io::Result<bool>) -> io::Result<()>,
    ) -> io::Result<()> {
        let mut remaining = self.excess;
        for &index in &self.indices {
            if remaining == Some(0) {
                break;
            }
            let item = &self.snapshot.items[index];
            let outcome = release(item);
            // 成功结果已经确认当前 inode 的分配量与盘点一致。缺失或失败没有可确认的回收量。
            if let Some(left) = remaining.as_mut().filter(|_| matches!(outcome, Ok(true))) {
                *left = left.saturating_sub(item.stamp.allocated);
            }
            progress(index, outcome)?;
        }
        Ok(())
    }

    pub(super) fn release(
        &self,
        item: &Item,
        services: (&DownloadManager, &Service),
        (period, lease): (Duration, Option<&Journal>),
    ) -> io::Result<bool> {
        // 额外的归属凭据也可能代表另一个仍活动的消费者。
        let [claim] = item.claims.as_slice() else {
            return Err(io::Error::other(crate::UiIssue::new("cache.reason.conflictingClaims", "多个业务凭据无法在同一次复核中确认")));
        };
        let anchor = self
            .snapshot
            .anchor_for(claim.owner.source)
            .ok_or_else(|| io::Error::other(crate::UiIssue::new("cache.reason.scanIdentityMissing", "缺少原扫描的活动目录身份")))?;
        // 原扫描的文件元数据必须和锁内重查的一致。
        let expected = observation(item, claim);
        let request = Release::new(&expected, anchor, (period, self.retained && item.state == State::Retained, lease));
        release_owned(services, &anchor.root, &request)
    }
}

// 所有执行路径都保留同一份用于重新授权的原始观察。
pub(super) fn observation(item: &Item, claim: &super::Claim) -> Observation {
    Observation { claim: claim.clone(), path: item.path.clone(), stamp: item.stamp.clone() }
}

fn release_owned((manager, games): (&DownloadManager, &Service), root: &Path, request: &Release<'_>) -> io::Result<bool> {
    // 每种来源仍在自己的业务锁内决定是否能解绑，排程不授予删除权限。
    match request.expected.claim.owner.source {
        Source::Download => download::cache_release(manager, root, request),
        Source::GameInstall => games.cache_release(manager, root, request),
        Source::Proton => proton::cache_release(manager, root, request),
        Source::ResourceUpdater => resource_updater::cache_release(root, request),
        Source::Logs => logging::cache_release(request),
    }
}
