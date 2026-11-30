//! 控制命令与阶段转换相互独立；实际状态提交仍由持任务锁的控制器执行。

use super::{DownloadError, DownloadManager, Phase, TaskId, TaskSnapshot};

impl Phase {
    /// 不确定发布结果或恢复冲突时，仍须保留任务对目标的占用。
    pub(super) fn holds_destination(self) -> bool {
        !matches!(self, Self::Completed | Self::Cancelled | Self::Failed)
    }

    /// 移交到只读历史后，不再向资源安装器交付可接管的下载任务。
    pub(super) fn archived(self) -> bool {
        !self.holds_destination() || self == Self::RecoveryConflict
    }

    /// 这些阶段允许阻塞等待结束。发布失败还需结合快照中的错误判定。
    pub fn is_settled(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled | Self::Paused | Self::RecoveryConflict)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Pause,
    Resume,
    Cancel,
    AckNetworkPause,
}

impl Phase {
    /// 控制状态只有等活动工人交回中断回执才转换为稳定意图。
    pub(super) fn drained(self, stopped: bool) -> Option<Self> {
        match (self, stopped) {
            (Self::Pausing, true) => Some(Self::Paused),
            (Self::Cancelling, true) => Some(Self::Cancelled),
            _ => None,
        }
    }

    /// 用户命令始终根据同一把状态锁内观察到的当前阶段裁决。
    pub(super) fn after(self, command: Command) -> Result<Self, DownloadError> {
        let (draining, drained) = match command {
            Command::Pause => (Self::Pausing, Self::Paused),
            Command::Cancel => (Self::Cancelling, Self::Cancelled),
            Command::Resume => return self.resuming(),
            Command::AckNetworkPause => return Ok(self),
        };
        self.stopping(draining, drained)
    }

    /// 在途写入必须排空，未派发的队列项可直接进入请求的稳定阶段。
    fn stopping(self, pending: Self, settled: Self) -> Result<Self, DownloadError> {
        use Phase::*;
        match self {
            Publishing => Ok(self),
            Queued | Paused | Backoff => Ok(settled),
            Probing | Downloading | Verifying | Pausing => Ok(pending),
            Cancelling | Cancelled if settled == Cancelled => Ok(self),
            phase => Err(DownloadError::State(phase)),
        }
    }

    /// 对已排队或活动的任务重复继续，返回当前阶段。
    fn resuming(self) -> Result<Self, DownloadError> {
        use Phase::*;
        match self {
            Paused => Ok(Queued),
            Queued | Probing | Downloading | Backoff | Verifying | Publishing => Ok(self),
            phase => Err(DownloadError::State(phase)),
        }
    }
}

impl DownloadManager {
    /// 返回接收意图的快照；等到 Paused 后才表示工作者和暂存已经静止。
    pub fn pause(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.scheduler.control(id, Command::Pause)
    }

    /// 继续时由调度器重新验证来源版本及可复用的区间。
    pub fn resume(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.scheduler.control(id, Command::Resume)
    }

    /// 父任务显式继续时先确认子任务的网络暂停，但不抢在父意图提交前联网。
    pub fn ack_network_pause(&self, id: TaskId) -> Result<(), DownloadError> {
        self.scheduler.control(id, Command::AckNetworkPause).map(|_| ())
    }

    /// 取消保留该任务的私有暂存，已有的最终文件不受影响。
    pub fn cancel(&self, id: TaskId) -> Result<TaskSnapshot, DownloadError> {
        self.scheduler.control(id, Command::Cancel)
    }
}
