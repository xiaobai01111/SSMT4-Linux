//! 标准 Rust 门面使用 log4rs 的根 Logger；跨进程事件仍直接交给有界管道。

use super::{Event, Level, Source, business, event::MAX_MESSAGE_BYTES, profile};
use log::{LevelFilter, Record, kv};
use log4rs::{
    append::Append,
    config::{Appender, Config, Logger, Root},
    filter::{Filter, Response},
};
use std::{
    fmt::{self, Write as _},
    sync::LazyLock,
};

// 若嵌入方已有全局门面，不覆盖它；结构化业务事件不经过全局门面。
static INSTALLED: LazyLock<bool> = LazyLock::new(|| {
    let appender = Appender::builder().filter(Box::new(NamespaceFilter)).build("diagnostic-queue", Box::new(AsyncAppender));
    // 根 Logger 接收上游 TRACE，再由宿主按模式映射到四个输出等级。
    let config = Config::builder()
        .appender(appender)
        .logger(Logger::builder().build("log4rs", LevelFilter::Off))
        // ureq 的传输日志可能包含 API 密钥及已签名的链接，不能进入诊断报告。
        .logger(Logger::builder().build("ureq", LevelFilter::Off))
        .logger(Logger::builder().build("ureq_proto", LevelFilter::Off))
        .build(Root::builder().appender("diagnostic-queue").build(LevelFilter::Trace))
        .expect("静态 log4rs 配置有效");
    log4rs::init_config(config).is_ok()
});

pub(super) fn install() -> bool {
    *INSTALLED
}

// 先检查活动会话和门限再分配字符串；第三方调用不必都进入队列。
#[derive(Debug)]
struct NamespaceFilter;

impl Filter for NamespaceFilter {
    fn filter(&self, record: &Record<'_>) -> Response {
        let allowed = business::active().is_some_and(|ingress| ingress.facade_enabled(level(record.level())));
        if allowed { Response::Neutral } else { Response::Reject }
    }
}

#[derive(Debug)]
struct AsyncAppender;

impl Append for AsyncAppender {
    fn append(&self, record: &Record<'_>) -> anyhow::Result<()> {
        // 队列拥堵计数在入口维护；不能让框架同步向 stderr 报告每次拒绝。
        if let Some(ingress) = business::active() {
            drop(ingress.push(Source::Rust, owned(record)));
        }
        Ok(())
    }

    fn flush(&self) {
        // 宿主的关闭屏障负责限时排空；门面不在调用线程执行任何 I/O。
        if let Some(ingress) = business::active() {
            ingress.request_flush();
        }
    }
}

// 只复制可观察的字段；借用的 log::Record 不跨线程。
fn owned(record: &Record<'_>) -> Event {
    let mut event = Event::unlocated(level(record.level()), ("rust_log", "record"), "");
    event.message = message(record.args());
    event.target = Some(target_name(record.target()));
    event.file = record.file().map(str::to_owned);
    event.line = record.line();
    // 当前位置和线程由真实本地调用者填写，不由消费线程伪造。
    event.local_origin();
    let result = record.key_values().visit(&mut Fields(&mut event.fields));
    if result.is_err() {
        event.tags.push("facade_fields_incomplete".into());
    }
    event
}

struct Fields<'a>(&'a mut serde_json::Map<String, serde_json::Value>);

impl<'a> kv::VisitSource<'a> for Fields<'_> {
    fn visit_pair(&mut self, key: kv::Key<'a>, value: kv::Value<'a>) -> Result<(), kv::Error> {
        if self.0.len() >= 32 {
            return Err(kv::Error::msg("门面字段数已达上限"));
        }
        if key.as_str().len() > 96 {
            return Ok(());
        }
        // 普通门面的标量直接保留类型；嵌套业务数据通过 Event.fields 提交，不运行任意 Debug。
        if let Some(json) = scalar(value) {
            self.0.insert(key.as_str().into(), json);
        }
        Ok(())
    }
}

// 标量直接保留 JSON 类型，不执行第三方值的 Debug 格式化。
fn scalar(value: kv::Value<'_>) -> Option<serde_json::Value> {
    value
        .to_borrowed_str()
        .map(bounded_string)
        .or_else(|| value.to_bool().map(Into::into))
        .or_else(|| value.to_u64().map(Into::into))
        .or_else(|| value.to_i64().map(Into::into))
        .or_else(|| value.to_f64().map(Into::into))
}

fn bounded_string(value: &str) -> serde_json::Value {
    // 截断提示不留下一个可能包含半截凭证的值。
    if value.len() <= 512 { value.into() } else { "[TRUNCATED]".into() }
}

// log4rs 使用双冒号命名，规范模型及作用域规则统一用点分隔。
pub(super) fn target_name(raw: &str) -> String {
    let name = raw.strip_prefix("ssmt4_linux::server::").or_else(|| raw.strip_prefix("ssmt4_linux::")).unwrap_or(raw);
    // 未登记的库后缀合并到已知祖先；避免无限扩张来源表。
    if name.len() > 120 {
        return "core".into();
    }
    let mut target = name.replace("::", ".").to_ascii_lowercase();
    if target != "core" && !target.starts_with("core.") {
        target.insert_str(0, "core.");
    }
    profile::registry().resolve_name(Source::Rust, &target).unwrap_or_else(|| "core".into())
}

fn message(args: &fmt::Arguments<'_>) -> String {
    if let Some(literal) = args.as_str() {
        return literal_message(literal);
    }
    let mut output = Message(String::new());
    // Display 超出事件上限时立即停止格式化；不先构建任意长度的 String。
    if output.write_fmt(*args).is_err() {
        return "[TRUNCATED]".into();
    }
    output.0
}

fn literal_message(literal: &str) -> String {
    if literal.len() <= MAX_MESSAGE_BYTES { literal.to_owned() } else { "[TRUNCATED]".into() }
}

// 拷贝停在有效 UTF-8 边界；上层用固定提示替代过长原文。
struct Message(String);

impl fmt::Write for Message {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        let end = text.floor_char_boundary(MAX_MESSAGE_BYTES - self.0.len());
        self.0.push_str(&text[..end]);
        if end == text.len() { Ok(()) } else { Err(fmt::Error) }
    }
}

// FATAL 是应用层语义，不把 log 原生 ERROR 擅自提升。
fn level(level: log::Level) -> Level {
    match level {
        log::Level::Error => Level::Error,
        log::Level::Warn => Level::Warning,
        log::Level::Info => Level::Info,
        log::Level::Debug => Level::Debug,
        log::Level::Trace => Level::Trace,
    }
}
