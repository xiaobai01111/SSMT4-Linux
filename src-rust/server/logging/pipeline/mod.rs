//! 宿主拥有关闭期限，生产者只借用入口；分发与设备 I/O 各自独立。

use super::{
    Event, Level, Policy, Source,
    live::{self, Ring},
    sinks::{self, Location, Notice},
};
use crossbeam_channel::{Receiver, Sender, TrySendError, bounded};
use serde_json::Value;
#[cfg(test)]
use serde_json::json;
use std::{
    io,
    sync::{
        Arc, RwLock,
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    },
    time::{Duration, Instant},
};
use time::OffsetDateTime;

mod delivery;
mod dispatch;
use delivery::Outputs;
use dispatch::{Receivers, Worker};

// 严重队列不能被普通流量借用。退出期限覆盖分发和全部设备。
const HIGH: usize = 128;
const NORMAL: usize = 512;
pub(crate) const SHUTDOWN: Duration = Duration::from_millis(750);

// 在入队时记下接收时钟，繁忙分发器晚处理不会改变该时间。
struct Input {
    source: Source,
    event: Event,
    received_at: OffsetDateTime,
    queued_at: Instant,
}

// 两个设备共用刷新的截止时间，门面刷新无需等待回执。
enum Command {
    Flush(sinks::Reply),
    FlushSoon,
    Stop(Instant),
}

// 输入丢弃、策略过滤和设备丢弃是三件不同的事，各有独立计数。
#[derive(Default)]
struct Metrics {
    received: AtomicU64,
    processed: AtomicU64,
    filtered: AtomicU64,
    dropped: AtomicU64,
    high_dropped: AtomicU64,
    invalid: AtomicU64,
    backlog: AtomicU64,
    consumer_failures: AtomicU64,
    shutdown_timeouts: AtomicU64,
}
// Pipeline 不交给生产者；退出动作只由持有它的 Logger 触发。
pub(super) struct Pipeline {
    pub ingress: Arc<Ingress>,
    dispatch_done: Receiver<()>,
    sink_done: [Receiver<()>; 2],
    #[cfg(test)]
    sink_counts: [Arc<sinks::Counts>; 2],
}

// 全局 Rust 门面只持有入口的弱引用，渲染和业务线程无需负责排空。
pub(super) struct Ingress {
    high: Sender<Input>,
    normal: Sender<Input>,
    commands: Sender<Command>,
    state: Arc<State>,
}

// 启动模式固定；查看器只借用同一分发器保存的文本。
struct State {
    id: String,
    policy: Policy,
    closed: AtomicBool,
    metrics: Metrics,
    ring: RwLock<Ring>,
    #[cfg(test)]
    started: Instant,
}

impl Pipeline {
    pub(super) fn new(id: String, policy: Policy, output: (Location, impl io::Write + Send + 'static)) -> Self {
        let (high, urgent) = bounded(HIGH);
        let (normal, regular) = bounded(NORMAL);
        let (commands, control) = bounded(8);
        let (notice, notices) = bounded::<Notice>(16);
        let state = Arc::new(State::new(id, policy));
        let outputs = Outputs::new(Arc::clone(&state), output, notice);
        let sink_done = [outputs.file.done.clone(), outputs.console.done.clone()];
        #[cfg(test)]
        let sink_counts = [Arc::clone(&outputs.file.counts), Arc::clone(&outputs.console.counts)];
        let worker = Worker::new(Arc::clone(&state), outputs);
        let (dispatch_done, started) = worker.spawn(Receivers { urgent, regular, control, notices });
        // 分发线程开不起来时设备通道断开，故障保留在会话统计。
        if started.is_err() {
            state.metrics.consumer_failures.fetch_add(1, Relaxed);
        }
        let ingress = Arc::new(Ingress { high, normal, commands, state });
        Self {
            ingress,
            dispatch_done,
            sink_done,
            #[cfg(test)]
            sink_counts,
        }
    }

    pub fn live_start(&self) -> u64 {
        self.ingress.state.live_start()
    }

    // 释放窗口专属缓存，不影响分发器与磁盘输出线程。
    pub fn live_stop(&self) {
        self.ingress.state.live_stop();
    }

    pub fn live_page(&self, after: u64) -> io::Result<Value> {
        self.ingress.state.live_page(after)
    }

    // 入口、设备和环分别计数，不能从文件写入量推断接收成功率。
    #[cfg(test)]
    pub fn stats(&self) -> Value {
        let state = &self.ingress.state;
        let m = &state.metrics;
        let file = &self.sink_counts[0];
        let console = &self.sink_counts[1];
        let processed = m.processed.load(Relaxed);
        let ring_size = state.ring.read().unwrap_or_else(|error| error.into_inner()).len();
        json!({
            "received": m.received.load(Relaxed), "processed": processed, "filtered": m.filtered.load(Relaxed),
            "dropped": m.dropped.load(Relaxed), "highDropped": m.high_dropped.load(Relaxed), "invalid": m.invalid.load(Relaxed),
            "queued": self.ingress.high.len() + self.ingress.normal.len(), "highQueued": self.ingress.high.len(),
            "backlogPeak": m.backlog.load(Relaxed), "written": file.written.load(Relaxed), "printed": console.written.load(Relaxed),
            "fileDropped": file.dropped.load(Relaxed), "consoleDropped": console.dropped.load(Relaxed),
            "fileErrors": file.errors.load(Relaxed), "consoleErrors": console.errors.load(Relaxed),
            "throughputPerSecond": processed as f64 / state.started.elapsed().as_secs_f64().max(0.001),
            "consumerFailures": m.consumer_failures.load(Relaxed),
            "shutdownTimeouts": m.shutdown_timeouts.load(Relaxed), "ringSize": ring_size,
        })
    }

    // 显式屏障只在受控命令和宿主关闭中使用。
    pub fn flush(&self, timeout: Duration) -> io::Result<()> {
        // 投递控制命令和收集两份回执都消耗调用方给出的同一个时间预算。
        let deadline = Instant::now() + timeout;
        let (reply, replies) = bounded(2);
        self.ingress.commands.send_deadline(Command::Flush(reply), deadline).map_err(|_| timed_out())?;
        wait_replies(&replies, 2, deadline)
    }

    fn shutdown(&self, deadline: Instant) {
        let state = &self.ingress.state;
        if state.closed.swap(true, Relaxed) {
            return;
        }
        if self.ingress.commands.send_deadline(Command::Stop(deadline), deadline).is_err() {
            state.metrics.shutdown_timeouts.fetch_add(1, Relaxed);
        }
        state.await_worker(&self.dispatch_done, deadline);
        // 卡住的 I/O 线程可能晚些退出，宿主不无限等设备或文件系统。
        for done in &self.sink_done {
            state.await_worker(done, deadline);
        }
    }
}

// Drop 不执行设备 I/O，超过期限的系统调用可能在后台晚些返回。
impl Drop for Pipeline {
    fn drop(&mut self) {
        self.shutdown(Instant::now() + SHUTDOWN);
    }
}

// 入口按模式过滤，后台线程负责归一化和编码。
impl Ingress {
    pub fn push(&self, source: Source, event: Event) -> io::Result<()> {
        let metrics = &self.state.metrics;
        event.validate().inspect_err(|_| {
            metrics.invalid.fetch_add(1, Relaxed);
        })?;
        metrics.received.fetch_add(1, Relaxed);
        if !self.state.policy.enabled(source, event.level) {
            metrics.filtered.fetch_add(1, Relaxed);
            // 策略过滤是成功处理；调用方不应把未采纳的低等级事件报成队列丢弃。
            return Ok(());
        }
        let urgent = event.level >= Level::Warning;
        self.enqueue(source, event, urgent).inspect_err(|_| self.count_drop(urgent))?;
        metrics.backlog.fetch_max((self.high.len() + self.normal.len()) as u64, Relaxed);
        Ok(())
    }

    fn enqueue(&self, source: Source, mut event: Event, urgent: bool) -> io::Result<()> {
        let tx = if urgent { &self.high } else { &self.normal };
        // 关闭或断开不是拥塞；发送端要能区分容量丢弃和不可用。
        if self.state.closed.load(Relaxed) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        if early_shed(event.level, tx.len()) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        // 限长发生在取走事件所有权之前；无需在生产线程作 JSON 往返。
        event.bound();
        let item = Input { source, event, received_at: OffsetDateTime::now_utc(), queued_at: Instant::now() };
        tx.try_send(item).map_err(|error| match error {
            TrySendError::Full(_) => io::ErrorKind::WouldBlock.into(),
            TrySendError::Disconnected(_) => io::ErrorKind::BrokenPipe.into(),
        })
    }

    // 仍累计所有实际拒收，错误类型则独立交给当前生产者。
    fn count_drop(&self, urgent: bool) {
        self.state.metrics.dropped.fetch_add(1, Relaxed);
        self.state.metrics.high_dropped.fetch_add(u64::from(urgent), Relaxed);
    }

    pub fn facade_enabled(&self, level: Level) -> bool {
        self.state.policy.enabled(Source::Rust, level)
    }

    pub fn request_flush(&self) {
        // 队列满仍正常计时刷新；非关闭期间的断连表示分发线程已失效。
        if let Err(TrySendError::Disconnected(_)) = self.commands.try_send(Command::FlushSoon)
            && !self.state.closed.load(Relaxed)
        {
            self.state.metrics.consumer_failures.fetch_add(1, Relaxed);
        }
    }
}

// 每个宿主只取一次启动模式，所有入口在入队前使用同一等级规则。
impl State {
    fn new(id: String, policy: Policy) -> Self {
        Self {
            id,
            policy,
            closed: AtomicBool::new(false),
            metrics: Metrics::default(),
            ring: RwLock::default(),
            #[cfg(test)]
            started: Instant::now(),
        }
    }

    fn live_start(&self) -> u64 {
        let mut ring = self.ring.write().unwrap_or_else(|error| error.into_inner());
        ring.start()
    }

    fn live_stop(&self) {
        let mut ring = self.ring.write().unwrap_or_else(|error| error.into_inner());
        ring.stop();
    }

    fn live_page(&self, after: u64) -> io::Result<Value> {
        live::page(&self.ring, after)
    }

    fn same_live_window(&self, first: Instant, next: Instant) -> bool {
        let ring = self.ring.read().unwrap_or_else(|error| error.into_inner());
        ring.same_window(first, next)
    }

    // 关闭令牌断开即已退出，只有直到期限仍在线才算超时。
    fn await_worker(&self, done: &Receiver<()>, deadline: Instant) {
        if done.recv_deadline(deadline) == Err(crossbeam_channel::RecvTimeoutError::Timeout) {
            self.metrics.shutdown_timeouts.fetch_add(1, Relaxed);
        }
    }
}

fn early_shed(level: Level, queued: usize) -> bool {
    // TRACE/DEBUG 提前让出普通席位，独立的严重通道不受它们影响。
    matches!(level, Level::Trace | Level::Debug) && queued >= NORMAL * 3 / 4
}

// 收集同一屏障的所有回执，不能把首个失败误解成其他设备已刷新。
fn wait_replies(replies: &Receiver<io::Result<()>>, count: usize, deadline: Instant) -> io::Result<()> {
    let mut result = Ok(());
    for _ in 0..count {
        let actual = replies.recv_deadline(deadline).map_err(|_| timed_out())?;
        result = result.and(actual);
    }
    result
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "等待日志排空超时")
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod benchmark;
#[cfg(test)]
mod test_support;
