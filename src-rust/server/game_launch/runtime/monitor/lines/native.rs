//! 从第三方自报的标头判断模块和等级。stderr、本地文件名与退出码都不提供故障证据。

use super::{
    evidence,
    policy::{self, Policy},
};
use crate::logging::Level;
use regex::Captures;
use serde_json::{Value, json};

// 颜色 SGR 可以剥离。其他控制串和大段无效 UTF-8 一律舍弃。
fn without_color(line: &str) -> std::borrow::Cow<'_, str> {
    pattern!(r"\x1b\[[0-9;:]*m").replace_all(line, "")
}

pub(super) fn printable(line: &str) -> bool {
    !pattern!(r"[\x00-\x08\x0b-\x0c\x0e-\x1f]").is_match(&without_color(line)) && line.matches('\u{fffd}').count() < 4
}

pub(super) fn clean(line: &str) -> String {
    // 单字节 CSI 必须在清除不可见字符前整段去掉，避免泄漏颜色参数。
    pattern!(r"\u009b[0-?]*[ -/]*[@-~]|[\x00-\x08\x0b-\x1f\x7f-\u009f\u00ad\u061c\u200b-\u200f\u2028-\u202e\u2060-\u2069\ufeff]")
        .replace_all(&without_color(line), "")
        .into_owned()
}

// 标头保留到生成事件为止，尚未把任何捕获组写入日志元数据。
struct Header<'a> {
    module: &'a str,
    level: Option<&'a str>,
    channel: Option<String>,
    fields: Value,
    api: Option<evidence::Api<'a>>,
    initialization: bool,
}

impl<'a> Header<'a> {
    fn new(module: &'a str, level: Option<&'a str>) -> Self {
        Self { module, level, channel: None, fields: json!({}), api: None, initialization: false }
    }

    fn record(mut self, source: &str, message: &str, policy: &Policy) -> Value {
        // 来源是实际的采集通道，独立于解析得到的发言模块。
        self.fields["stream"] = source.into();
        let level = normalized(self.level.unwrap_or_default(), &policy.plain.trace_aliases);
        let mut fields = serde_json::Map::from_iter([
            ("module".into(), json!(self.module)),
            ("event".into(), json!("output")),
            ("level".into(), json!(level)),
            ("message".into(), json!(message)),
            ("fields".into(), self.fields),
        ]);
        // 未识别的字段直接省略，沿用原有的协议约定。
        fields.extend(self.level.map(|name| ("nativeLevel".into(), json!(name))));
        fields.extend(self.channel.map(|name| ("channel".into(), json!(name))));
        let mut event = Value::Object(fields);
        policy.evidence.annotate(message.trim(), &mut event, (self.api, self.initialization));
        event
    }
}

// 框架有固定等级集合，扩展名称只通过声明映射到对应等级。
fn normalized(name: &str, trace_aliases: &[String]) -> &'static str {
    if trace_aliases.iter().any(|alias| name.eq_ignore_ascii_case(alias)) {
        return "TRACE";
    }
    match Level::from_native(name) {
        Level::Warning => "WARN",
        level => level.as_str(),
    }
}

// 采集入口已经校验活动资源；按行查询只访问进程缓存。
pub(super) fn event(text: &str, source: &str) -> Option<Value> {
    classify(text, source, policy::current().ok()?)
}

pub(super) fn classify(text: &str, source: &str, policy: &Policy) -> Option<Value> {
    let message = clean(text);
    // 识别忽略首尾空白，记录仍保留原始缩进及采集通道。
    let raw = message.trim();
    if raw.is_empty() {
        return None;
    }
    if raw.eq_ignore_ascii_case(&policy.stack.title) {
        return Some(stack_record(source, &message, policy));
    }
    let header = windows(raw, source, policy).or_else(|| timed(raw, policy)).unwrap_or_else(|| plain(raw, source, policy));
    Some(header.record(source, &message, policy))
}

pub(super) fn stack(source: &str, policy: &Policy) -> Value {
    stack_record(source, &policy.stack.title, policy)
}

fn stack_record(source: &str, message: &str, policy: &Policy) -> Value {
    json!({"module":policy.stack.module,"event":"stack_reported","level":"UNKNOWN","message":message,"fields":{"stream":source}})
}

// Windows 进程号和线程号来自受限的协议捕获组，资源只负责频道分类。
fn windows<'a>(raw: &'a str, source: &'a str, policy: &'a Policy) -> Option<Header<'a>> {
    let envelope =
        pattern!(r"(?i)^(?:[0-9]+\.[0-9]+:)?(?:([a-f0-9]{1,8}):)?([a-f0-9]{1,8}):(err|error|warn|fixme|trace|info):([a-z0-9_-]+):");
    let captures = envelope.captures(raw);
    if let Some(header) = captures.as_ref().and_then(|found| api(raw, found, policy)) {
        return Some(header);
    }
    if let Some(severity) = policy.windows.source_levels.get(source) {
        return Some(Header::new(source, first(severity, raw)));
    }
    ordinary(captures?, policy)
}

fn api<'a>(raw: &'a str, caps: &Captures<'a>, policy: &'a Policy) -> Option<Header<'a>> {
    let channel = caps.get(4)?.as_str();
    let route = policy.windows.api.iter().find(|rule| rule.pattern.is_match(channel))?;
    let body = &raw[caps.get(0)?.end()..];
    let (function, body) = api_function(body, channel, policy);
    Some(Header { api: Some(evidence::Api { function, body }), ..windows_header(caps, &route.module, policy) })
}

fn api_function<'a>(body: &'a str, channel: &'a str, policy: &Policy) -> (&'a str, &'a str) {
    // 带频道的构建将函数名写在下一分量。直接从函数起始的构建沿用首分量。
    let function = policy.windows.function.captures(body);
    match function.and_then(|found| Some((found.get(1)?.as_str(), found.get(0)?.end()))) {
        Some((name, end)) => (name, body[end..].trim_start()),
        None => (channel, body.trim_start()),
    }
}

fn ordinary<'a>(caps: Captures<'a>, policy: &'a Policy) -> Option<Header<'a>> {
    let label = caps.get(3)?.as_str();
    let channel = caps.get(4)?.as_str();
    // 单纯的普通频道仍遵循原有的四种等级与频道字符边界。
    let ordinary = pattern!(r"(?i)^(?:err|warn|fixme|trace)$").is_match(label) && !channel.contains('-');
    if !ordinary || policy.windows.excluded.is_match(channel) {
        return None;
    }
    let name = channel.to_ascii_lowercase();
    let module = policy.windows.channels.get(&name).unwrap_or(&policy.windows.module);
    Some(windows_header(&caps, module, policy))
}

fn windows_header<'a>(caps: &Captures<'a>, module: &'a str, policy: &Policy) -> Header<'a> {
    let name = caps[4].to_ascii_lowercase();
    let level = caps.get(3).map(|label| label.as_str());
    let mut header = Header::new(module, level);
    // 只记录登记允许的频道，函数名或未知频道仍留在清洗后的正文。
    if policy.windows.channels.contains_key(&name) {
        header.channel = Some(name);
    }
    header.fields["wineThreadId"] = (&caps[2]).into();
    if let Some(pid) = caps.get(1) {
        header.fields["wineProcessId"] = pid.as_str().into();
    }
    header
}

// 带时间的标头只报告来源自报的数值 PID，与被监督的宿主 PID 分开。
fn timed<'a>(raw: &'a str, policy: &'a Policy) -> Option<Header<'a>> {
    let (rule, caps) = policy.timed.iter().find_map(|rule| Some((rule, rule.pattern.captures(raw)?)))?;
    let mut header = Header::new(&rule.module, Some(caps.get(2)?.as_str()));
    header.fields["emittingPid"] = caps[1].parse::<u64>().ok()?.into();
    Some(header)
}

fn plain<'a>(raw: &'a str, source: &'a str, policy: &'a Policy) -> Header<'a> {
    // 先用自报标头分类。只有没有标头时才沿用采集通道声明的默认目标。
    let target = policy.plain.targets.iter().find(|rule| rule.pattern.is_match(raw));
    let fallback = policy.plain.fallback.get(source).map_or(source, String::as_str);
    let module = target.map_or(fallback, |rule| rule.module.as_str());
    let severity = policy.plain.level_overrides.get(module).unwrap_or(&policy.plain.level);
    let mut header = Header::new(module, first(severity, raw));
    header.initialization = target.is_some_and(|rule| rule.initialization);
    header
}

fn first<'a>(pattern: &regex::Regex, raw: &'a str) -> Option<&'a str> {
    let field = pattern.captures(raw)?.get(1)?;
    let name = field.as_str();
    // 等级字段只保留短标识，避免捕获组把正文扩展进结构化等级。
    (name.len() <= 16 && name.bytes().all(|byte| byte.is_ascii_alphabetic())).then_some(name)
}
