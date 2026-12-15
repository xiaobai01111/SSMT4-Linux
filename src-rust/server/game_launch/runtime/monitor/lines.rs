//! 每个输出源独立拼接字节、识别控制串和归并栈帧，绝不跨管道拼接。

use super::Sink;
use serde_json::Value;
use std::time::{Duration, Instant};

// 只复制用于首部对照的两个环境字段，不向采集器传入其他用户变量。
pub(super) fn header_plan(plan: &serde_json::Value) -> serde_json::Value {
    let mut header = serde_json::json!({"windowsArgv":plan["windowsArgv"],"env":{}});
    for key in proton::header_fields().into_iter().flatten() {
        header["env"][key] = plan["env"][key].clone();
    }
    header
}

// 每个固定表达式只编译一次，不让游戏输出控制解析规则。
macro_rules! pattern {
    ($value:expr) => {{
        static PATTERN: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| regex::Regex::new($value).expect("原生日志格式"));
        &*PATTERN
    }};
}

mod evidence;
mod native;
mod policy;
pub(super) use policy::current as log_policy;
pub(in crate::server) use policy::validate_resources;
mod proton;
#[cfg(test)]
mod tests;

const MAX_BYTES: usize = 2048;
const FLUSH_AFTER: Duration = Duration::from_millis(75);

pub(super) fn is_proton_build(text: &str) -> bool {
    // 聚合日志首部与磁盘版本探测共用同一受限构建号规则。
    policy::literal(text) && log_policy().is_ok_and(|policy| policy.build.entire(text))
}

pub(super) struct Lines {
    source: String,
    bytes: Vec<u8>,
    skipping: bool,
    terminal: bool,
    // 只有新建且已确认属于本轮的聚合文件才设置首部。
    header: Option<proton::Header>,
    pending: Option<Value>,
    queued: Option<Instant>,
}

// 文件尾行可显示，但不能把缺失的 LF 当成完整的 Proton 自报边界。
struct Line<'a> {
    text: &'a str,
    visible: bool,
    terminated: bool,
}

impl Lines {
    pub(super) fn new(source: &str) -> Self {
        Self {
            source: source.into(),
            bytes: Vec::with_capacity(MAX_BYTES + 1),
            skipping: false,
            terminal: false,
            header: None,
            pending: None,
            queued: None,
        }
    }

    // 普通的管道无法证明文件起点，只有重定向文件使用这一构造函数。
    pub(super) fn proton(plan: &Value) -> Self {
        Self { header: Some(proton::Header::new(plan)), ..Self::new("runtime.proton") }
    }

    pub(super) fn chunk(&mut self, bytes: &[u8], sink: &mut Sink) {
        // 先按 LF 寻找边界。解码推迟到整行就绪，避免在 UTF-8 字符内部拆分。
        for part in bytes.split_inclusive(|byte| *byte == b'\n') {
            if self.skipping {
                self.skipping = !part.ends_with(b"\n");
                continue;
            }
            let segment = part.strip_suffix(b"\n").unwrap_or(part);
            // 多保留一个字节作为溢出标志，仍可用行首判断是否为栈帧。
            let keep = (MAX_BYTES + 1 - self.bytes.len()).min(segment.len());
            self.bytes.extend_from_slice(&segment[..keep]);
            if segment.len() < part.len() {
                self.complete(true, sink);
            }
        }
    }

    pub(super) fn finish(&mut self, sink: &mut Sink) {
        // EOF 也发布未终止的尾行，未对齐的缺口则由 skip 丢弃。
        if !self.bytes.is_empty() {
            self.complete(false, sink);
        }
        self.skip(true, sink);
    }

    pub(super) fn skip(&mut self, aligned: bool, sink: &mut Sink) {
        // 发生缺口后禁止再信任头部。若起始位置未知，舍弃至下一个换行。
        self.bytes.clear();
        self.skipping = !aligned;
        self.header = None;
        self.publish(sink);
    }

    pub(super) fn flush_due(&mut self, sink: &mut Sink) {
        // 低频输出也要及时可见。计时从首条开始，连续栈帧不会无限延期。
        if self.queued.is_some_and(|start| start.elapsed() >= FLUSH_AFTER) {
            self.queued = None;
            self.publish(sink);
        }
    }

    fn publish(&mut self, sink: &mut Sink) {
        if let Some(event) = self.pending.take() {
            sink.record(event);
        }
    }

    fn enqueue(&mut self, event: Value, sink: &mut Sink) {
        self.publish(sink);
        self.pending = Some(event);
        self.queued.get_or_insert_with(Instant::now);
    }

    fn complete(&mut self, terminated: bool, sink: &mut Sink) {
        // 暂时移出字节缓冲，处理结束后交还原有容量。
        let mut bytes = std::mem::take(&mut self.bytes);
        let raw = String::from_utf8_lossy(&bytes[..bytes.len().min(MAX_BYTES)]);
        let text = raw.strip_suffix('\r').unwrap_or(&raw);
        let visible = !self.terminal_block(text) && bytes.len() <= MAX_BYTES && native::printable(text);
        self.capture(Line { text, visible, terminated }, sink);
        bytes.clear();
        self.bytes = bytes;
    }

    fn terminal_block(&mut self, line: &str) -> bool {
        // OSC 和 DCS 可跨行，连同负载一直舍弃至终止符。
        if !self.terminal && !pattern!(r"\x1b[\]P_X^]|[\u0090\u009d]").is_match(line) {
            return false;
        }
        self.terminal = !pattern!(r"\x07|\x1b\\|\u009c").is_match(line);
        true
    }

    fn capture(&mut self, line: Line<'_>, sink: &mut Sink) {
        // 只有本次聚合文件开头的有效自报可以生成专用记录。
        if let Some(event) = self.header.as_mut().and_then(|header| header.inspect(&line)) {
            self.report(event, line.visible, sink);
            return;
        }
        let marked = log_policy().is_ok_and(|policy| policy.stack.frame.is_match(line.text));
        let frame = pattern!(r"(?i)^\s+(?:at\s|File\s)|^\s*#[0-9]+\s|^\s+[0-9]+:\s0x");
        if marked || (self.pending.is_some() && frame.is_match(line.text)) {
            self.stack(line, marked, sink);
            return;
        }
        if !line.visible || !sink.ready(line.text) {
            self.publish(sink);
            sink.drop_line();
        } else if let Some(event) = native::event(line.text, &self.source) {
            self.enqueue(event, sink);
        } else {
            self.publish(sink);
        }
    }

    fn report(&mut self, event: Value, visible: bool, sink: &mut Sink) {
        // 损坏的原行算一次舍弃，比对结果仍可作为 unknown 进入同一限流队列。
        if !visible {
            sink.drop_line();
        }
        if sink.ready("") {
            self.enqueue(event, sink);
        } else {
            sink.drop_line();
        }
    }

    fn stack(&mut self, line: Line<'_>, marked: bool, sink: &mut Sink) {
        // WineDbg 新的零号栈帧开始独立记录，不挂到相邻异常或前一进程。
        if marked
            && !self.collecting_trace(line.text)
            && let Ok(policy) = log_policy()
        {
            self.enqueue(native::stack(&self.source, policy), sink);
        }
        if !sink.ready(line.text) {
            sink.gap();
            return;
        }
        let message = if line.visible { native::clean(line.text) } else { "[DISCARDED]".into() };
        let event = self.pending.as_mut().expect("栈帧仅在事件后处理");
        let stack = event["stack"].as_str().unwrap_or_default();
        // 栈单独按 UTF-8 字节限额，防止多条短帧绕过单条预算。
        let separator = if stack.is_empty() { "" } else { "\n" };
        if stack.len() + separator.len() + message.len() <= MAX_BYTES {
            event["stack"] = format!("{stack}{separator}{message}").into();
        } else {
            sink.gap();
        }
    }

    fn collecting_trace(&self, line: &str) -> bool {
        self.pending.as_ref().is_some_and(|event| {
            event["event"] == "stack_reported"
                && (event["stack"].is_null() || log_policy().is_ok_and(|policy| !policy.stack.restart.is_match(line)))
        })
    }
}
