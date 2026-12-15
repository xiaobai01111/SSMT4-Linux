//! 每个游戏父任务只维持一个小窗口。
//! 网络工人、连接、重试和限速均由原下载服务调度。

mod frozen;
mod pause;
mod proof;
use super::{manifest, progress::Report};
use crate::server::{
    download::{DownloadError, DownloadManager, Meter, TaskId, TaskSnapshot},
    filesystem::Root,
};
pub(super) use frozen::asset_spec;
pub(crate) use frozen::{Disposition, Frozen, decode, parent_of};
pub(crate) use pause::ack_network_pauses;
#[cfg(test)]
pub(crate) use proof::recheck;
pub(super) use proof::verify_checksum;
pub(crate) use proof::{Stamp, Verified, recheck_at};
use std::{
    collections::VecDeque,
    fs::File,
    io,
    path::Path,
    time::{Duration, Instant},
};

const WINDOW: usize = 8;
pub(crate) enum Outcome {
    Ready(Box<Verified>),
    Paused { reason: Option<String>, received: u64 },
    Cancelled,
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_owned())
}
fn at(path: &str, e: io::Error) -> io::Error {
    io::Error::new(e.kind(), format!("游戏资源 {path}：{e}"))
}
fn failure(e: DownloadError) -> io::Error {
    match e {
        DownloadError::Io(e) => e,
        other => io::Error::other(other),
    }
}

// 管理器已按请求、代号、文件和块摘要重建成员。首屏只合计恢复后的确认值，
// 不恢复上个进程的在途字节，也不在这里唤醒暂停中的成员。
pub(super) fn confirmed(manager: &DownloadManager, frozen: &Frozen) -> io::Result<u64> {
    let mut bytes = 0;
    for index in manager.game_members(frozen)? {
        let snap = manager.snapshot(frozen.id_at(index)?).map_err(failure)?;
        bytes += snap.confirmed_bytes.min(frozen.plan.assets[index].size);
    }
    Ok(bytes)
}

struct Window<'a> {
    manager: &'a DownloadManager,
    frozen: Frozen,
    media: File,
    // 活跃集合包括重启前已提交但尚未排空的成员，而不是仅记录本轮刚创建的任务。
    active: Vec<usize>,
    pending: VecDeque<usize>,
    completed: VecDeque<usize>,
    stamps: Vec<Option<Stamp>>,
    // 发布量用于传输进度；
    // 安装仍要求每个已发布成员都有单独核对过的 Stamp。
    published: u64,
    // 成员移出活跃集时保留它实际接收的字节，含重传，独立于可续传进度。
    completed_received: u64,
    completed_written: u64,
    resumes: Vec<TaskId>,
}

impl<'a> Window<'a> {
    fn attach(manager: &'a DownloadManager, frozen: Frozen) -> io::Result<Self> {
        // 只固定一份介质根；后续校验都从这个 FD 逐级定位，不依赖当前目录。
        let media = frozen.media(true)?;
        let count = frozen.plan.assets.len();
        let registered = manager.game_members(&frozen)?;
        let mut result = Self {
            manager,
            frozen,
            media,
            active: Vec::with_capacity(WINDOW),
            pending: VecDeque::new(),
            completed: VecDeque::new(),
            stamps: vec![None; count],
            published: 0,
            completed_received: 0,
            completed_written: 0,
            resumes: Vec::new(),
        };
        // 私有编号来自已校验所有权的索引；
        // 不能以猜到相邻数字作为查询或控制的凭据。
        let mut existing = vec![false; count];
        for i in registered {
            existing[i] = true;
            result.active.push(i);
        }
        for (i, seen) in existing.into_iter().enumerate() {
            if !seen {
                result.pending.push_back(i);
            }
        }
        Ok(result)
    }

    fn snapshot(&self, i: usize) -> io::Result<TaskSnapshot> {
        self.manager.snapshot(self.frozen.id_at(i)?).map_err(failure)
    }

    // 仅扣除已确认范围和已发布成员，不把 HTTP 重传或易失性缓冲视作磁盘空间。
    fn space(&self, confirmed: u64) -> io::Result<()> {
        let mut remaining = self.frozen.plan.total_size - self.published - confirmed;
        if let Some(unpacked_bytes) = self.frozen.plan.install.unpacked_bytes() {
            remaining = remaining.checked_add(unpacked_bytes).ok_or_else(|| invalid("下载与解包所需容量溢出"))?;
        }
        let space = Root::open_dir(self.frozen.root())?.filesystem_space(Path::new("."))?;
        if !space.has_enough_space(remaining) {
            return Err(io::Error::new(io::ErrorKind::StorageFull, "游戏资源卷可用空间不足"));
        }
        Ok(())
    }

    // 全窗口检查通过后再派工：复用已授权的旧成员优先，新增成员仍受同一上限约束。
    fn submit(&mut self) -> io::Result<()> {
        for id in self.resumes.drain(..) {
            self.manager.resume(id).map_err(failure)?;
        }
        while self.active.len() < WINDOW {
            let Some(i) = self.pending.pop_front() else {
                break;
            };
            let parent = self.frozen.destination(i, true)?;
            self.manager.submit_game_member(&self.frozen, i, &parent).map_err(|e| at(&self.frozen.plan.assets[i].path, failure(e)))?;
            self.active.push(i);
        }
        Ok(())
    }

    fn settle_one(&mut self, i: usize) -> io::Result<()> {
        let a = &self.frozen.plan.assets[i];
        let stamp = proof::verify_member(self.manager, (&self.frozen, i), &self.media).map_err(|e| at(&a.path, e))?;
        self.stamps[i] = Some(stamp);
        Ok(())
    }

    fn run(&mut self, mut progress: impl FnMut(u64, u64, (u64, u64)) -> io::Result<()>, report: Report<'_>) -> io::Result<Disposition> {
        let mut checked_space = false;
        let mut meter = Meter::new(Instant::now());
        let mut last_received = None;
        let mut disk = Meter::new(Instant::now());
        let mut last_written = None;
        loop {
            let intent = self.frozen.disposition()?;
            if intent != Disposition::Run {
                return Ok(intent);
            }
            // 恢复时必须先观察整个旧窗口；
            // 若发现未确认的网络暂停，一个兄弟成员也不唤醒。
            let observation = self.observe_active()?;
            if observation.network {
                return Ok(Disposition::Pause);
            }
            // 首轮发生在派工前。暂停期间保留的成员快照只建立基线，不算作继续后的流量。
            let previous = last_received.replace(observation.received).unwrap_or(observation.received);
            let now = Instant::now();
            let rate = meter.network_rate(now, observation.received - previous);
            let prior = last_written.replace(observation.written).unwrap_or(observation.written);
            let write_rate = disk.network_rate(now, observation.written - prior);
            if !checked_space {
                self.space(observation.confirmed)?;
                checked_space = true;
            }
            self.submit()?;
            // 进度回调失败也必须经过 drain，不能遗留没有业务所有者的写者。
            // 这里的 100% 只表示传输完成，不会产生游戏安装登记。
            progress(observation.bytes, self.frozen.plan.total_size, (rate, write_rate))?;
            // submit 已填满窗口或用尽待派列表；
            // 活跃集为空就不可能还有未派成员。
            if self.active.is_empty() {
                return self.verify_tail(report, (progress, meter));
            }
            if let Some(i) = self.completed.pop_front() {
                self.settle_one(i)?;
                continue;
            }
            std::thread::sleep(Duration::from_millis(80));
        }
    }

    // 已证明的文件数与清单长度必须精确相等；
    // 找不到的凭据不能用空文件补齐。
    fn finish(self, report: Report<'_>) -> io::Result<Outcome> {
        // 消费窗口后 Verified 接管唯一的冻结计划，部署无需再复制元数据。
        let stamps: Option<Vec<_>> = self.stamps.into_iter().collect();
        let result = Verified::new(self.frozen, stamps.ok_or_else(|| invalid("游戏资源缺少已验证成员"))?);
        result.check_tree(&self.media, report)?;
        Ok(Outcome::Ready(Box::new(result)))
    }
}

pub(crate) fn download(
    manager: &DownloadManager,
    task: (&Path, i64),
    (progress, report): (impl FnMut(u64, u64, (u64, u64)) -> io::Result<()>, Report<'_>),
) -> io::Result<Outcome> {
    let mut window = Window::attach(manager, Frozen::load(task.0, task.1)?)?;
    let result = window.run(progress, report);
    let result = match result {
        Err(e) if e.kind() == io::ErrorKind::Interrupted => persisted_stop(&window.frozen, e),
        other => other,
    };
    match result {
        Ok(Disposition::Run) => window.finish(report),
        Ok(Disposition::Pause) => window.drain(false),
        Ok(Disposition::Cancel) => window.drain(true),
        Err(e) => {
            window.drain(false)?;
            Err(e)
        }
    }
}

// 提交子任务与暂停可能交错，以已经持久化的父意图收敛，不能把这个窗口误报为失败。
fn persisted_stop(frozen: &Frozen, error: io::Error) -> io::Result<Disposition> {
    match frozen.disposition()? {
        Disposition::Run => Err(error),
        intent => Ok(intent),
    }
}
