//! 控制台、文件与查看器共用同一条单行文本。

use super::State;
use crate::logging::{
    Level,
    format::LogEvent,
    sinks::{self, Kind, Location, Notice, Sink, Work},
};
use crossbeam_channel::Sender;
use std::{
    io,
    sync::{Arc, atomic::Ordering::Relaxed},
};

pub(super) struct Outputs {
    state: Arc<State>,
    pub file: Sink,
    pub console: Sink,
    file_available: bool,
}

impl Outputs {
    pub fn new(state: Arc<State>, (location, terminal): (Location, impl io::Write + Send + 'static), notices: Sender<Notice>) -> Self {
        let file_available = !matches!(location, Location::None);
        let file_args = (location, state.id.clone());
        let (file, file_start) = sinks::file(file_args, notices.clone());
        let (console, console_start) = sinks::console(terminal, notices.clone());
        for (kind, start) in [(Kind::File, file_start), (Kind::Console, console_start)] {
            publish_start_failure(&state, &notices, (kind, start));
        }
        Self { state, file, console, file_available }
    }

    pub fn route(&self, event: LogEvent, count: u64, failed: Option<Kind>) {
        let text = Arc::new(event.text_line(count).into_bytes());
        // 每个输出只持有同一份文本的引用，绝不会单独修改时间或正文。
        let priority = event.level >= Level::Warning;
        // 故障记录不回到原设备，避免递归输出错误。
        if self.file_available && failed != Some(Kind::File) {
            self.file.line(Arc::clone(&text), priority);
        }
        if failed != Some(Kind::Console) {
            self.console.line(Arc::clone(&text), priority);
        }
        let mut ring = self.state.ring.write().unwrap_or_else(|error| error.into_inner());
        ring.add(text, event.queued_at);
    }

    // 两个设备独立回执，调用方使用同一个截止时间。
    pub fn flush(&self, reply: &sinks::Reply) {
        self.console.enqueue(Work::Flush(reply.clone()));
        self.file.enqueue(Work::Flush(reply.clone()));
    }

    // 释放文件会话只需关闭落盘端，终端与实时窗口继续接收日志。
    pub fn close_file(&self, reply: sinks::Reply) {
        self.file.enqueue(Work::Close(reply));
    }
}

// 启动故障与设备异常使用同一种载体，不重新走全局门面。
fn publish_start_failure(state: &State, notices: &Sender<Notice>, (kind, result): (Kind, io::Result<()>)) {
    let Err(error) = result else {
        return;
    };
    state.metrics.consumer_failures.fetch_add(1, Relaxed);
    let notice =
        Notice { kind, code: "LOG_CONSUMER", message: "无法启动日志输出线程", error, queued_at: std::time::Instant::now() };
    if notices.try_send(notice).is_err() {
        state.metrics.dropped.fetch_add(1, Relaxed);
    }
}
