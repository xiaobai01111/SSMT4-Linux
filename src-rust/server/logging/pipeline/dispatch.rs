//! 分发器只做内存工作，按优先级从有界通道取得输入。

use super::{Command, Input, State, delivery::Outputs};
use crate::logging::{Event, Level, Source, format, sinks::Notice};
use crossbeam_channel::{Receiver, after, bounded, select_biased};
use std::{
    io,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{Arc, atomic::Ordering::Relaxed},
    thread,
    time::{Duration, Instant},
};

const URGENT_BURST: usize = 8;
// 有限突发量保障控制命令和普通事件在严重事件洪峰下推进。
const REPEAT_WINDOW: Duration = Duration::from_millis(100);

// 窗口从首条记录开始，重复不会延长截止时间。
struct Pending {
    event: format::LogEvent,
    source: Source,
    count: u64,
    deadline: Instant,
}

pub(super) struct Receivers {
    pub urgent: Receiver<Input>,
    pub regular: Receiver<Input>,
    pub control: Receiver<Command>,
    pub notices: Receiver<Notice>,
}

// 输出设备线程和分发线程有独立的关闭令牌。
pub(super) struct Worker {
    state: Arc<State>,
    outputs: Outputs,
    streak: usize,
    pending: Option<Pending>,
}

impl Worker {
    pub fn new(state: Arc<State>, outputs: Outputs) -> Self {
        Self { state, outputs, streak: 0, pending: None }
    }

    pub fn spawn(mut self, inputs: Receivers) -> (Receiver<()>, io::Result<()>) {
        // 通道断开表示分发器已放下各输出的发送端，宿主不需要无限 join。
        let (finished, done) = bounded::<()>(1);
        let started = thread::Builder::new()
            .name("diagnostic-dispatch".into())
            .spawn(move || {
                // 分发消费者异常时，入口剩余项不会自动转移到设备。
                let result = catch_unwind(AssertUnwindSafe(|| self.run(&inputs)));
                if result.is_err() {
                    self.state.metrics.consumer_failures.fetch_add(1, Relaxed);
                    self.state.metrics.dropped.fetch_add((inputs.urgent.len() + inputs.regular.len()) as u64, Relaxed);
                }
                drop(self);
                drop(finished);
            })
            .map(drop);
        (done, started)
    }

    fn run(&mut self, inputs: &Receivers) {
        // 已排队警告先于普通事件，除非普通队列已等待一个突发周期。
        loop {
            self.give_regular_turn(&inputs.regular);
            // select 直接使用剩余时长，不为每条事件新建定时通道；无待发记录时无限等待。
            let wait = self.pending.as_ref().map_or(Duration::MAX, |line| line.deadline.saturating_duration_since(Instant::now()));
            // 控制消息优先于负载，持续的业务流量不能无限延后显式刷盘。
            select_biased! {
                recv(inputs.control) -> command => if !self.command(inputs, command) { break; },
                recv(inputs.notices) -> notice => if let Ok(notice) = notice { self.notice(notice); },
                recv(inputs.urgent) -> item => self.receive(item, true),
                recv(inputs.regular) -> item => self.receive(item, false),
                default(wait) => self.publish_pending(),
            }
        }
        self.publish_pending();
    }

    fn receive(&mut self, item: Result<Input, crossbeam_channel::RecvError>, urgent: bool) {
        let Ok(item) = item else {
            return;
        };
        self.streak = if urgent { self.streak.saturating_add(1) } else { 0 };
        self.input(item);
    }

    fn give_regular_turn(&mut self, regular: &Receiver<Input>) {
        if self.streak < URGENT_BURST {
            return;
        }
        // 重流量下仍保留普通通道的处理机会，不把它变为只进不出的队列。
        self.streak = 0;
        if let Ok(item) = regular.try_recv() {
            self.input(item);
        }
    }

    // 三种控制命令共享有限快照，任何生产者都不能无限延长排空。
    fn command(&mut self, inputs: &Receivers, command: Result<Command, crossbeam_channel::RecvError>) -> bool {
        let Ok(command) = command else {
            return false;
        };
        self.drain(inputs);
        self.publish_pending();
        match command {
            Command::Flush(reply) => self.outputs.flush(&reply),
            Command::FlushSoon => {
                // 门面 flush 没有等待者，设备仍依各自通道顺序刷新。
                let (reply, _) = bounded(2);
                self.outputs.flush(&reply);
            }
            Command::Stop(deadline) => {
                self.stop(&inputs.notices, deadline);
                return false;
            }
        }
        true
    }

    // 无法归一化的数据只计数，不把无效记录写给输出设备。
    fn input(&mut self, input: Input) {
        let source = input.source;
        let Some(event) = self.normalize(input) else {
            self.publish_pending();
            return;
        };
        self.state.metrics.processed.fetch_add(1, Relaxed);
        // 输入一直可读时不会走 select 的超时分支，合并前仍要检查截止时间。
        if let Some(line) = &mut self.pending
            && line.source == source
            && line.event.same_line(&event)
            && Instant::now() < line.deadline
            && self.state.same_live_window(line.event.queued_at, event.queued_at)
        {
            line.count += 1;
            return;
        }
        self.publish_pending();
        self.pending = Some(Pending { event, source, count: 1, deadline: Instant::now() + REPEAT_WINDOW });
    }

    fn publish_pending(&mut self) {
        if let Some(line) = self.pending.take() {
            self.outputs.route(line.event, line.count, None);
        }
    }

    // 仅转发固定设备诊断，不在另一设备重放可能已部分写入的原文。
    fn notice(&mut self, notice: Notice) {
        self.publish_pending();
        let input = self.notice_input(&notice);
        if let Some(event) = self.normalize(input) {
            self.outputs.route(event, 1, Some(notice.kind));
        }
    }

    fn notice_input(&self, notice: &Notice) -> Input {
        let mut event = Event::new(Level::Error, ("logging", "output_error"), notice.message).with_error(notice.code, &notice.error);
        event.bound();
        Input { source: Source::Rust, event, received_at: time::OffsetDateTime::now_utc(), queued_at: notice.queued_at }
    }

    fn normalize(&self, input: Input) -> Option<format::LogEvent> {
        match format::normalize_received(input.source, input.event, (input.received_at, input.queued_at)) {
            Ok(event) => Some(event),
            Err(_) => {
                self.state.metrics.invalid.fetch_add(1, Relaxed);
                None
            }
        }
    }

    fn drain(&mut self, inputs: &Receivers) {
        // 屏障只排空有限快照，并发生产者不能无限延长它。
        let urgent = inputs.urgent.try_iter().take(inputs.urgent.len());
        let regular = inputs.regular.try_iter().take(inputs.regular.len());
        for item in urgent.chain(regular) {
            self.input(item);
        }
    }

    fn stop(&mut self, notices: &Receiver<Notice>, deadline: Instant) {
        let (reply, responses) = bounded(2);
        self.outputs.flush(&reply);
        drop(reply);
        self.await_sinks(notices, &responses, (deadline, 2));
        // 终端故障先报告给仍开着的文件；收尾错误仍可交给终端。
        let (reply, responses) = bounded(1);
        self.outputs.close_file(reply);
        self.await_sinks(notices, &responses, (deadline, 1));
    }

    // 等待最后一批设备回执时仍处理设备故障提示。
    fn await_sinks(&mut self, notices: &Receiver<Notice>, responses: &Receiver<io::Result<()>>, (deadline, count): (Instant, usize)) {
        let clock = after(deadline.saturating_duration_since(Instant::now()));
        let mut remaining = count;
        while remaining > 0 {
            select_biased! {
                recv(clock) -> _ => break,
                recv(notices) -> item => if let Ok(item) = item { self.notice(item); },
                recv(responses) -> response => if response.is_ok() { remaining -= 1; } else { break; },
            }
        }
        for notice in notices.try_iter().take(16) {
            self.notice(notice);
        }
    }
}
