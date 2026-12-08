//! 分发线程过滤公开字段，只编码一次单行文本供所有输出使用。

use super::{Event, Level, Source, profile, public_text::scrub_owned, valid_operation};
use std::{fmt::Write, io, time::Instant};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

// 私有结构帧上限包含 JSON 的转义开销和末尾的换行。
pub(super) const MAX_EVENT_BYTES: usize = 64 * 1024;

pub(super) struct LogEvent {
    timestamp: OffsetDateTime,
    pub(super) queued_at: Instant,
    target: String,
    pub(super) level: Level,
    message: String,
    cause: Option<String>,
    stack: Option<String>,
    operation_id: Option<String>,
    application_id: Option<String>,
}

impl LogEvent {
    // 应用及操作标识不同的事件不合并，即使恰好显示相同的正文。
    pub(super) fn same_line(&self, other: &Self) -> bool {
        self.level == other.level
            && self.target == other.target
            && self.message == other.message
            && self.cause == other.cause
            && self.stack == other.stack
            && self.operation_id == other.operation_id
            && self.application_id == other.application_id
    }

    pub(super) fn text_line(&self, count: u64) -> String {
        let cause = self.cause.as_deref().unwrap_or("");
        let stack = self.stack.as_deref().unwrap_or("");
        let mut line = String::with_capacity(64 + self.target.len() + self.message.len() + cause.len() + stack.len());
        let t = self.timestamp.to_offset(UtcOffset::UTC);
        write!(line, "{} {:02}:{:02}:{:02}.{:03} ", t.date(), t.hour(), t.minute(), t.second(), t.millisecond())
            .expect("String 写入不可失败");
        line.push_str(self.level.as_str());
        line.push_str(" [");
        line.push_str(&self.target);
        line.push_str("] ");
        single_line(&mut line, &self.message);
        // 原因的续行与正文一样转义，不丢失子进程输出的细节。
        if !cause.is_empty() {
            line.push('：');
            single_line(&mut line, cause);
        }
        if let Some(operation) = self.operation_id.as_deref() {
            line.push_str(" [诊断 ");
            single_line(&mut line, operation);
            line.push(']');
        }
        // 原生执行器可能把栈帧附在出错事件上；转义后仍保留在同一条日志里。
        if !stack.is_empty() {
            line.push_str(" | ");
            single_line(&mut line, stack);
        }
        // 重复次数属于行尾，三种输出都获得已经完成的同一行。
        if count > 1 {
            write!(line, " *{count}").expect("String 写入不可失败");
        }
        line.push('\n');
        line
    }
}

// 把来源校验和命名空间解析保持为同一条路径，避免入口与输出的分类分歧。
pub(super) fn canonical_target(source: Source, event: &Event) -> String {
    profile::registry().resolve(source, event)
}

/// 派发线程接收已限长的输入和入队时钟，排队造成的延迟不伪装成业务时间。
pub(super) fn normalize_received(
    source: Source,
    mut event: Event,
    (received_at, queued_at): (OffsetDateTime, Instant),
) -> io::Result<LogEvent> {
    // 只处理可见副本；接收协议和业务回执不使用这些显示字段。
    scrub_owned(&mut event.message);
    for value in [&mut event.cause, &mut event.stack].into_iter().flatten() {
        scrub_owned(value);
    }
    event.validate()?;
    let target = canonical_target(source, &event);
    // 来源时间不合法时使用接收时间；附带时区的合法时间在输出时转换到 UTC。
    let timestamp = event.timestamp.take().and_then(|time| OffsetDateTime::parse(&time, &Rfc3339).ok());
    Ok(LogEvent {
        timestamp: timestamp.unwrap_or(received_at),
        queued_at,
        target,
        level: event.level.unified(),
        message: event.message,
        cause: event.cause,
        stack: event.stack,
        operation_id: event.operation_id.filter(|id| valid_operation(id)),
        application_id: event.application_id,
    })
}

// 文本输出转义行分隔符，不能把一条消息伪装成多条日志。
fn single_line(output: &mut String, value: &str) {
    for ch in value.chars() {
        match ch {
            '\r' => output.push_str("\\r"),
            '\n' => output.push_str("\\n"),
            '\t' => output.push_str("\\t"),
            _ => output.push(ch),
        }
    }
}
