//! 终端后台线程独占输出设备，停滞不阻塞读取历史或刷新磁盘。

use super::{Counts, Kind, Notice, Sink, Work, acknowledge, publish, spawn};
use crossbeam_channel::{Receiver, Sender};
use std::{
    io::{self, Write},
    sync::atomic::Ordering::Relaxed,
};

pub(in crate::server::logging) fn console(output: impl Write + Send + 'static, notices: Sender<Notice>) -> (Sink, io::Result<()>) {
    spawn("diagnostic-console", move |rx, counts| {
        let mut actor = Actor { output, notices, failed: false };
        actor.run(rx, counts);
    })
}

struct Actor<W> {
    output: W,
    notices: Sender<Notice>,
    failed: bool,
}

impl<W: Write> Actor<W> {
    fn run(&mut self, rx: &Receiver<Work>, counts: &Counts) {
        // 行和屏障在同一队列中，确认表示前面的字节已经交给终端。
        for work in rx {
            match work {
                Work::Line(line) => self.record(&line, counts),
                Work::Flush(reply) | Work::Close(reply) => acknowledge(reply, self.flush(counts)),
            }
        }
    }

    fn record(&mut self, line: &[u8], counts: &Counts) {
        // 已失效的设备仍须接收关闭屏障，但不重复报告相同错误。
        if self.failed {
            counts.dropped.fetch_add(1, Relaxed);
            return;
        }
        // 即使系统先写出部分字节，未写完整的行也不能计为已交付。
        let result = self.output.write_all(line);
        match result {
            Ok(()) => {
                counts.written.fetch_add(1, Relaxed);
            }
            Err(error) => {
                counts.dropped.fetch_add(1, Relaxed);
                self.report(counts, &error);
            }
        }
    }

    // 失败设备仍参与屏障，返回明确失败而不让调用者无限等待。
    fn flush(&mut self, counts: &Counts) -> io::Result<()> {
        if self.failed {
            // 不从屏障重试永久失效的终端；失败诊断由分发器独立发布。
            return Err(disabled());
        }
        let result = self.output.flush();
        result.inspect_err(|error| self.report(counts, error))
    }

    // 第一次失败发送提示，后续由计数和显式屏障显示影响。
    fn report(&mut self, counts: &Counts, error: &io::Error) {
        if std::mem::replace(&mut self.failed, true) {
            return;
        }
        counts.errors.fetch_add(1, Relaxed);
        let notice = Notice {
            kind: Kind::Console,
            code: "LOG_TERMINAL",
            message: "终端日志不可写，其他输出不受影响",
            error: io::Error::new(error.kind(), error.to_string()),
            queued_at: std::time::Instant::now(),
        };
        publish(&self.notices, counts, notice);
    }
}

fn disabled() -> io::Error {
    io::Error::other("日志输出不可写")
}
