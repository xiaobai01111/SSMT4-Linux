//! 发送者描述操作及可选诊断信息。宿主在接收后独立添加会话、时钟与来源。

use super::{Level, limits};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::{error::Error, io, panic::Location, time::Instant};

pub(super) const MAX_LABEL_BYTES: usize = 256;
pub(super) const MAX_MESSAGE_BYTES: usize = 4096;

// 发送结构保持旧构造器可用；新版的上下文按实际可用性填写。
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Event {
    pub level: Level,
    pub module: String,
    pub event: String,
    pub message: String,
    // 业务错误码用于关联处理位置，cause 单独保留底层原因链。
    #[serde(alias = "errorCode")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[serde(alias = "stackTrace")]
    pub stack: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    // 行号从一开始计数；前端无法确认时省略。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    // 请求编号跨 IPC 使用；异步工人通过持久任务号继续关联。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub game_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    // 数值诊断只描述一次失败的网络尝试，不携带远端地址。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transfer_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    // 已实际观察到的重试数，首发计为零。
    pub retry_count: Option<u8>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,

    // 时间和目标是来源建议；归一化后才用于显示。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    // 适配器只记录已识别的原生等级词，与统一严重度独立。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native_level: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    // 原文随结构帧转发，不绕过宿主的统一写入器。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub process_id: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_name: Option<String>,
    // 没有观察到的调用链不得由会话号或请求号补齐。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_span_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    // 错误链的元素来自实际的底层错误，不按任意多行文本猜测栈帧。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub error_chain: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    // 结构字段保留数字和布尔类型；键及嵌套值在入队前统一限额。
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub fields: Map<String, Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

/// IPC 诊断号由主进程生成；不把任意环境变量或路径当作关联字段。
pub fn valid_operation(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| if matches!(i, 8 | 13 | 18 | 23) { byte == b'-' } else { byte.is_ascii_hexdigit() })
}

impl Event {
    /// 记录调用方的源码位置。渲染器反序列化的事件只接受它实际取得的位置。
    #[track_caller]
    pub fn new(level: Level, name: (&str, &str), message: &str) -> Self {
        let caller = Location::caller();
        let mut event = Self::unlocated(level, name, message);
        event.file = Some(caller.file().into());
        event.line = Some(caller.line());
        event.local_origin();
        event
    }

    // 仅本地生产者知道调用线程；接收转发事件绝不能填入写者的进程号。
    pub(super) fn local_origin(&mut self) {
        self.process_id = Some(std::process::id());
        self.thread_id = Some(rustix::thread::gettid().as_raw_nonzero().get() as u64);
        self.thread_name = std::thread::current().name().map(str::to_owned);
    }

    /// 转发第三方事件不把适配器的源码位置当成原产地。
    pub fn unlocated(level: Level, (module, event): (&str, &str), message: &str) -> Self {
        Self {
            level,
            module: prefix(module, MAX_LABEL_BYTES),
            event: prefix(event, MAX_LABEL_BYTES),
            message: prefix(message, MAX_MESSAGE_BYTES),
            file: None,
            line: None,
            code: None,
            cause: None,
            stack: None,
            task_id: None,
            operation_id: None,
            game_id: None,
            phase: None,
            transfer_id: None,
            source_index: None,
            retry_count: None,
            wait_ms: None,
            timestamp: None,
            target: None,
            native_level: None,
            channel: None,
            raw_message: None,
            application_id: None,
            process_id: None,
            thread_id: None,
            thread_name: None,
            trace_id: None,
            span_id: None,
            parent_span_id: None,
            request_id: None,
            error_chain: Vec::new(),
            tags: Vec::new(),
            fields: Map::new(),
            duration_ms: None,
        }
    }

    /// 快照名称由游戏执行器协议保留，不能由普通输出使用。
    pub(crate) fn is_launch_detail(&self) -> bool {
        self.module == "application.launch" && matches!(self.event.as_str(), "launch_arguments" | "launch_environment")
    }

    /// 并行任务使用调用方已经分配的标识，便于将重试与原任务关联。
    pub fn with_task(mut self, task_id: impl ToString) -> Self {
        self.task_id = Some(task_id.to_string());
        self
    }

    /// 持续时间采用单调时钟，系统时间调整不会产生负耗时。
    pub fn elapsed_since(mut self, started: Instant) -> Self {
        self.duration_ms = Some(started.elapsed().as_millis().try_into().unwrap_or(u64::MAX));
        self
    }

    pub(super) fn validate(&self) -> io::Result<()> {
        let required = [&self.module, &self.event, &self.message];
        if required.iter().any(|text| text.trim().is_empty()) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "日志缺少模块、事件名或消息"));
        }
        if !self.level.is_event() {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "日志等级无效"));
        }
        // 前后端使用同一等级集合；即使绕过主进程校验也不接受零行号。
        if self.line == Some(0) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "日志源码行号无效"));
        }
        Ok(())
    }

    /// 生产者入队前限制尺寸，避免超大事件挤占队列。
    pub(super) fn bound(&mut self) {
        limits::bound(self);
    }

    /// 保存最外层错误及其来源；限制深度以处理第三方 Error 中意外出现的循环。
    pub fn with_error(mut self, code: &str, error: &(dyn Error + 'static)) -> Self {
        self.code = Some(code.into());
        let mut reasons = vec![error.to_string()];
        let mut source = error.source();
        while let Some(cause) = source.take().filter(|_| reasons.len() < 16) {
            reasons.push(cause.to_string());
            source = cause.source();
        }
        reasons.dedup();
        self.cause = Some(reasons.join("\n"));
        if reasons.len() > 1 {
            self.error_chain = reasons;
        }
        self
    }
}

// 避免将已经超出单字段预算的借用文本完整复制进队列条目。
fn prefix(value: &str, max: usize) -> String {
    if value.len() > max { "[TRUNCATED]".into() } else { value.into() }
}
