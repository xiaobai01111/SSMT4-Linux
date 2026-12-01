//! 游戏执行器的私有帧被转发到当前全局写者。

mod protocol;
mod raw_output;
mod warning;
mod writer;

use crate::logging::{Event, Level};
use protocol::{Counts, Frame, errno, exit_reason, exit_status, public_category};
pub(super) use protocol::{Stage, framed_lines};
use serde_json::{Value, json};
use std::{
    fmt::Write as _,
    io::{self, Read},
    time::Instant,
};
use warning::{Loss, Warning};
pub(super) use writer::FD_ENV;
use writer::{Writer, native_settings};

// 进程终态与日志通道状态独立，写入失败不改变启动结果。
pub(super) struct Capture<'a> {
    writer: Writer,
    app: &'a str,
    pid: Option<u32>,
    exited: bool,
    counted: bool,
    loss: Loss,
    failed: bool,
    start: Instant,
}

impl<'a> Capture<'a> {
    pub(super) fn begin(app: &'a str) -> Self {
        Self::with_writer(app, Writer::begin())
    }

    fn with_writer(app: &'a str, writer: Writer) -> Self {
        // 启动准备阶段还没有监督器 PID，转发故障仍属于本次会话。
        Self { writer, app, pid: None, exited: false, counted: false, loss: Loss::default(), failed: false, start: Instant::now() }
    }

    pub(super) fn settings(&mut self, token: &str) -> Value {
        let mut settings = native_settings();
        // 私密日志位置失效时，仍交付原有采集配置和实际启动回执。
        match raw_output::settings(self.app, token) {
            Ok(Some(raw)) => settings["rawOutput"] = raw,
            Ok(None) => (),
            Err(_) => self.loss.raw_output_incomplete = true,
        }
        settings
    }

    pub(super) fn opened(&self, name: Option<&str>) {
        let name = name.filter(|name| !name.trim().is_empty()).unwrap_or(self.app);
        // 展示名可含多字节字符；限长不能破坏事件正文的 UTF-8。
        let name = &name[..name.floor_char_boundary(256)];
        self.external(Event::unlocated(Level::Info, ("application.launch", "launch_started"), &format!("准备启动游戏：{name}")));
    }

    pub(super) fn collector_incomplete(&mut self) {
        self.loss.collector_incomplete = true;
    }

    pub(super) fn check_completion(&mut self) {
        // 正常路径需要真实终态和终帧；主动终止由调用者排除，不伪造缺失证据。
        if !self.failed && (!self.exited || !self.counted) {
            self.collector_incomplete();
        }
    }

    pub(super) fn failed(&mut self, stage: Stage, error: &io::Error) {
        self.launch_failed(stage, errno(error));
    }

    fn launch_failed(&mut self, stage: Stage, category: Option<&str>) {
        // Rust 和 Node 可以先后发现同一故障；只提交明确观察到的第一个阶段。
        if std::mem::replace(&mut self.failed, true) {
            return;
        }
        let mut event =
            Event::unlocated(Level::Error, ("application.launch", "launch_failed"), &format!("游戏启动阶段失败：{}", stage.as_str()));
        event.process_id = self.pid;
        event.fields.insert("stage".into(), json!(stage));
        if let Some(category) = category.filter(|&value| public_category(value)) {
            event.fields.insert("category".into(), json!(category));
        }
        self.external(event);
    }

    // 故障时排空剩余字节，不能因为一条坏记录中断游戏或把其余半行重新当控制帧。
    pub(super) fn drain(&mut self, input: impl Read) -> io::Result<()> {
        let complete = framed_lines(input, 32 * 1024, |bytes| match serde_json::from_slice(bytes) {
            Ok(frame) => self.handle_frame(frame),
            Err(_) => self.collector_incomplete(),
        })?;
        if !complete {
            self.collector_incomplete();
        }
        Ok(())
    }

    fn handle_frame(&mut self, frame: Frame) {
        let launch = matches!(&frame, Frame::Launch { .. });
        // 只让专用 Launch 帧携带启动快照，普通输出不能伪造。
        match frame {
            Frame::Start { pid, fields } => self.started(pid, fields),
            Frame::Record { event } | Frame::Launch { event } => self.process_record(event, launch),
            Frame::Failed { stage, category } => self.launch_failed(stage, category.as_deref()),
            Frame::Unavailable => self.collector_incomplete(),
            Frame::Exit { code, signal, reason } => self.exit(code, signal, reason.as_deref()),
            Frame::Counts(counts) => self.capture_counts(counts),
        }
    }

    fn process_record(&self, event: Event, launch: bool) {
        // 两类记录共享实际 spawn 边界，但只有专用帧能成为启动快照。
        let Some(pid) = self.pid else {
            return;
        };
        if launch {
            self.launch_detail(event, pid);
        } else if !event.is_launch_detail() {
            self.external(event);
        }
    }

    fn launch_detail(&self, mut event: Event, pid: u32) {
        // 快照绑定实际已启动的 PID，不能从 stdout 推断 argv 或 env。
        if !event.is_launch_detail() {
            return;
        }
        event.level = Level::Info;
        event.process_id = Some(pid);
        self.external(event);
    }

    fn capture_counts(&mut self, counts: Counts) {
        // Node 只发送一次累计快照；重复或补发的终帧不能把计数翻倍。
        self.counted = true;
        self.loss.collector_dropped = self.loss.collector_dropped.max(counts.discarded());
        // 原始字节的写入结果不改变统一日志的弃置计数。
        if let Some(raw) = &counts.raw_output {
            self.loss.raw_output_truncated |= raw.truncated;
            self.loss.raw_output_incomplete |= raw.incomplete;
        }
        let message = if counts.incomplete() {
            self.collector_incomplete();
            "采集器已报告统计，但未确认排空"
        } else {
            "采集器已排空"
        };
        let mut event = Event::unlocated(Level::Info, ("application.lifecycle", "capture_counts"), message);
        event.fields = counts.fields();
        self.external(event);
    }

    fn started(&mut self, pid: u32, fields: serde_json::Map<String, Value>) {
        if pid == 0 || self.pid.is_some() {
            return;
        }
        self.pid = Some(pid);
        self.start = Instant::now();
        // 只有监督器的 spawn 回调能够填写这里的 PID。
        let mut event = Event::unlocated(Level::Info, ("application.launch", "process_spawned"), &format!("游戏命令已启动（PID {pid}）"));
        event.process_id = Some(pid);
        event.fields = fields;
        self.external(event);
    }

    fn exit(&mut self, code: Option<i32>, signal: Option<i32>, reason: Option<&str>) {
        if self.pid.is_none() || self.exited {
            return;
        }
        let Some((level, key, value)) = exit_status(code, signal) else {
            return;
        };
        // 包装器状态不是 Windows 内进程状态，不能从状态猜测故障原因。
        self.exited = true;
        let message = format!("游戏命令已退出（{key}={value}）");
        let mut event = Event::unlocated(level, ("application.exit", "process_exit"), &message).elapsed_since(self.start);
        event.process_id = self.pid;
        event.fields.insert(key.into(), json!(value));
        if let Some(reason) = reason.filter(|&value| exit_reason(value)) {
            event.fields.insert("reason".into(), json!(reason));
        }
        self.external(event);
    }

    fn external(&self, mut event: Event) {
        // 游戏归属取自启动会话，不允许采集帧为另一款游戏写入日志。
        event.application_id = Some(self.app.to_owned());
        if let Err(error) = self.writer.submit(event) {
            self.loss.submit_failed(error.kind());
        }
    }

    pub(super) fn finish(self) -> Vec<Warning> {
        let mut warnings = self.loss.warnings(matches!(&self.writer, Writer::Standalone(_)));
        // 先记录已知原因，转发失联时也能通过独立业务回执报告。
        if !warnings.is_empty() {
            self.report_warning(&warnings);
        }
        // 先尝试排空已接受的记录，再把收尾异常加进业务回执；不猜测尚未确认的条数。
        let late = self.writer.finish().filter(|&reason| !self.loss.duplicate_shutdown_reason(reason));
        if let Some(reason) = late {
            warnings.push(Warning::flag(reason));
        }
        warnings
    }

    fn report_warning(&self, warnings: &[Warning]) {
        let mut message = String::from("游戏日志采集不完整");
        for warning in warnings {
            write!(message, "；{warning}").expect("写入 String 不会失败");
        }
        let mut event = Event::unlocated(Level::Warning, ("application.launch", "capture_unavailable"), &message);
        event.application_id = Some(self.app.to_owned());
        // 汇总失败不能算作游戏丢失的又一条日志，也不会递归生成警告。
        drop(self.writer.submit(event));
    }
}

#[cfg(test)]
mod tests;
