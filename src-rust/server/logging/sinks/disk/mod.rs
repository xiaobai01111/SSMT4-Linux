//! 独立队列向当前会话分卷写入，设备失败不阻塞其他输出。

use super::{Counts, Kind, Location, Notice, Reply, Sink, Work, acknowledge, publish, spawn};
use crate::{logging::output::Session, server::filesystem::open_fixed_logs_dir};
use crossbeam_channel::{Receiver, Sender};
use std::{
    io,
    sync::atomic::Ordering::Relaxed,
    time::{Duration, Instant},
};

mod batch;
use batch::Batch;
// 同时受时间、字节和行数保护；一条记录永不拆在两个批次里。
const INTERVAL: Duration = Duration::from_millis(75);
// 失败退避只限制打开路径，不影响终端与实时环。
const OPEN_RETRY: Duration = Duration::from_secs(1);

pub(in crate::server::logging) fn file(args: (Location, String), notices: Sender<Notice>) -> (Sink, io::Result<()>) {
    spawn("diagnostic-file", move |rx, counts| Disk::new(args, notices).run(rx, counts))
}

// 打开失败的设备保留故障，后续屏障可查到定时刷新的结果。
struct Disk {
    location: Location,
    id: String,
    notices: Sender<Notice>,
    active: Option<Session>,
    retry_at: Instant,
    batch: Batch,
    outage: bool,
    unreported: Option<io::Error>,
}

impl Disk {
    fn new((location, id): (Location, String), notices: Sender<Notice>) -> Self {
        Self { location, id, notices, active: None, retry_at: Instant::now(), batch: Batch::default(), outage: false, unreported: None }
    }

    fn run(&mut self, rx: &Receiver<Work>, counts: &Counts) {
        // 启动失败也要进入设备故障状态，即使还没有生产者提交日志。
        self.ensure(counts);
        // 即时命令和排空后的写失败共享一份诊断状态。
        while let Ok(work) = rx.recv() {
            if self.receive(work, counts) {
                self.fill(rx, counts);
            }
        }
        self.finish(counts);
    }

    // 不断有新数据也不能延长第一条进入批次的消息期限。
    fn fill(&mut self, rx: &Receiver<Work>, counts: &Counts) {
        let deadline = Instant::now() + INTERVAL;
        while self.batch.has_capacity() {
            let Ok(work) = rx.recv_deadline(deadline) else {
                break;
            };
            if !self.receive(work, counts) {
                break;
            }
        }
        self.flush(counts, false);
    }

    // 命令在批次中间抵达时，必须处理它之前的完整记录。
    fn receive(&mut self, work: Work, counts: &Counts) -> bool {
        match work {
            Work::Line(line) => {
                self.batch.push(&line);
                true
            }
            Work::Flush(reply) => {
                self.barrier(counts, reply, false);
                false
            }
            Work::Close(reply) => {
                self.barrier(counts, reply, true);
                false
            }
        }
    }

    fn barrier(&mut self, counts: &Counts, reply: Reply, retire: bool) {
        // 关闭前先处理完整批次；只有刷新屏障才需要同步无待写行的会话。
        self.flush(counts, !retire);
        if retire {
            self.finish(counts);
        }
        acknowledge(reply, self.take_error());
    }

    fn ensure(&mut self, counts: &Counts) {
        if matches!(self.location, Location::None) || self.active.is_some() || Instant::now() < self.retry_at {
            return;
        }
        match self.open_location() {
            Ok(file) => {
                self.active = Some(file);
                self.outage = false;
            }
            Err(error) => self.open_failed(counts, error),
        }
    }

    fn open_failed(&mut self, counts: &Counts, error: io::Error) {
        self.failure(counts, ("LOG_OPEN", "无法创建会话日志，其他输出不受影响"), error);
        self.retry_at = Instant::now() + OPEN_RETRY;
    }

    // 打开范围只取宿主生成的会话号和受控目录。
    fn open_location(&self) -> io::Result<Session> {
        let (dir, policy) = match &self.location {
            Location::User(policy) => (open_fixed_logs_dir(true)?, *policy),
            #[cfg(test)]
            Location::Directory(directory) => (directory.try_clone()?, Default::default()),
            Location::None => unreachable!("无日志文件目标"),
        };
        Session::begin(dir, &self.id, policy)
    }

    // 未确认写入的行按设备丢弃计数，而非归入生产者拒收。
    fn flush(&mut self, counts: &Counts, sync_idle: bool) {
        let pending = self.batch.pending();
        if pending != 0 {
            // 有新记录才重新尝试打开；失败只归因于打开，不再报一次写入错误。
            self.ensure(counts);
        } else if !sync_idle {
            return;
        }
        let confirmed = if let Some(active) = self.active.as_mut() {
            let (confirmed, result) = if pending == 0 {
                // 无待写行时，仍须同步首次发布或重试上次未完成的写入。
                (0, active.flush())
            } else {
                let (bytes, lines) = self.batch.records();
                active.append_records(bytes, lines)
            };
            self.finish_write(counts, result);
            confirmed
        } else {
            0
        };
        if pending != 0 {
            counts.written.fetch_add(confirmed, Relaxed);
            counts.dropped.fetch_add(pending - confirmed, Relaxed);
            self.batch.clear();
        }
    }

    fn finish_write(&mut self, counts: &Counts, result: io::Result<()>) {
        match result {
            Ok(()) => self.outage = false,
            Err(error) => self.failure(counts, ("LOG_WRITE", "会话日志写入失败，其他输出不受影响"), error),
        }
    }

    fn finish(&mut self, counts: &Counts) {
        let Some(mut active) = self.active.take() else {
            return;
        };
        // 退出发布最后一卷并释放锁，归档不会再开启一个空文件。
        if let Err(error) = active.finish() {
            self.failure(counts, ("LOG_CLOSE", "关闭会话日志失败"), error);
        }
    }

    fn take_error(&mut self) -> io::Result<()> {
        self.unreported.take().map_or(Ok(()), Err)
    }

    fn failure(&mut self, counts: &Counts, label: (&'static str, &'static str), error: io::Error) {
        counts.errors.fetch_add(1, Relaxed);
        // 连续故障只发一次通知；每次失败仍单独计入设备统计。
        if !std::mem::replace(&mut self.outage, true) {
            self.notice(counts, label, &error);
        }
        // 定时刷新的失败保留到下一次显式屏障，而不是空批次时返回虚假成功。
        self.unreported.get_or_insert(error);
    }

    fn notice(&self, counts: &Counts, (code, message): (&'static str, &'static str), error: &io::Error) {
        // 设备提示与下一次屏障各自消费错误，提示只保留类别和文本。
        let item =
            Notice { kind: Kind::File, code, message, error: io::Error::new(error.kind(), error.to_string()), queued_at: Instant::now() };
        publish(&self.notices, counts, item);
    }
}
