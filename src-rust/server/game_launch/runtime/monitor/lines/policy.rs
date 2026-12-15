//! 编译一份活动资源的日志识别规则，保留宿主的字段类型及结构化事件协议。

use super::evidence::Evidence;
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use std::{collections::BTreeMap, io, ops::Deref, sync::OnceLock};

const MODULE: &str = "nativeLogRules";
const MAX_RULES: usize = 32;
const MAX_NODES: usize = 512;

#[derive(Deserialize)]
#[serde(try_from = "String")]
pub(super) struct Pattern(Regex);

impl TryFrom<String> for Pattern {
    type Error = String;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        // 每个表达式及其运行缓存使用明确预算，进程不会从日志行编译规则。
        if text.len() > 512 {
            return Err("表达式超过 512 字节".into());
        }
        let pattern = RegexBuilder::new(&text)
            .size_limit(128 * 1024)
            .dfa_size_limit(128 * 1024)
            .nest_limit(24)
            .build()
            .map_err(|error| format!("表达式无效：{error}"))?;
        if pattern.is_match("") {
            return Err("表达式匹配空行".into());
        }
        Ok(Self(pattern))
    }
}

impl Pattern {
    // 版本证据要求整段匹配，避免扩展规则意外从路径或命令中提取片段。
    pub(super) fn entire(&self, text: &str) -> bool {
        self.find(text).is_some_and(|found| found.start() == 0 && found.end() == text.len())
    }
}

impl Deref for Pattern {
    type Target = Regex;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// 版本格式约束整份模块，日志行不能声明新的结构化事件类型。
pub(in crate::server::game_launch::runtime::monitor) struct Policy {
    version: u8,
    pub(super) build: Pattern,
    pub(super) windows: Windows,
    pub(super) timed: Vec<Tagged>,
    pub(super) plain: Plain,
    pub(super) stack: Stack,
    pub(in crate::server::game_launch::runtime::monitor) evidence: Evidence,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// Windows 标头中的进程号和线程号由宿主读取，频道目标由资源决定。
pub(super) struct Windows {
    pub(super) module: String,
    pub(super) channels: BTreeMap<String, String>,
    pub(super) api: Vec<Tagged>,
    pub(super) function: Pattern,
    pub(super) source_levels: BTreeMap<String, Pattern>,
    pub(super) excluded: Pattern,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
// 普通文本可按顺序选择自报模块，找不到匹配时沿用采集通道。
pub(super) struct Plain {
    pub(super) level: Pattern,
    pub(super) fallback: BTreeMap<String, String>,
    pub(super) level_overrides: BTreeMap<String, Pattern>,
    pub(super) trace_aliases: Vec<String>,
    pub(super) targets: Vec<Tagged>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 每项只提供模块与匹配式，默认不标记运行初始化。
pub(super) struct Tagged {
    pub(super) module: String,
    pub(super) pattern: Pattern,
    #[serde(default)]
    pub(super) initialization: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// 只有匹配声明的调试器标头才另开栈记录；归并仍由通用采集器控制。
pub(super) struct Stack {
    pub(super) module: String,
    pub(super) title: String,
    pub(super) frame: Pattern,
    pub(super) restart: Pattern,
}

// 独立交付候选直接读取绑定的资源，不占用运行会话的静态缓存。
pub(in crate::server) fn validate_resources() -> io::Result<()> {
    load().map(drop)
}

// 加载型错误带模块位置，语义错误指出对应规则组。独立发布预检用同样的业务读取入口。
pub(super) fn load() -> io::Result<Policy> {
    let document: toml::Value = crate::distribution::runtime(MODULE)?;
    let mut remaining = MAX_NODES;
    require(within_budget(&document, &mut remaining), "规则数量")?;
    let policy: Policy = document.try_into().map_err(|error| io::Error::other(format!("运行模块 {MODULE}：{error}")))?;
    policy.validate()?;
    Ok(policy)
}

// 解码各字段之前先核对总量及分组大小，单条匹配式的内存预算随后生效。
pub(super) fn within_budget(node: &toml::Value, remaining: &mut usize) -> bool {
    let Some(left) = remaining.checked_sub(1) else { return false };
    *remaining = left;
    match node {
        toml::Value::Array(items) => items.len() <= MAX_RULES && items.iter().all(|item| within_budget(item, remaining)),
        toml::Value::Table(entries) => entries.len() <= MAX_RULES && entries.values().all(|item| within_budget(item, remaining)),
        _ => true,
    }
}

pub(in crate::server::game_launch::runtime::monitor) fn current() -> io::Result<&'static Policy> {
    static POLICY: OnceLock<Result<Policy, String>> = OnceLock::new();
    // 进程固定使用启动时取得的快照，对失败也只读取一次。
    POLICY.get_or_init(|| load().map_err(|error| error.to_string())).as_ref().map_err(|error| io::Error::other(error.clone()))
}

// 结构检查兼顾字段类型与捕获数量，失败在创建游戏进程前报告。
impl Policy {
    fn validate(&self) -> io::Result<()> {
        require(self.version == 1, "版本")?;
        self.windows.validate()?;
        self.plain.validate()?;
        require(routes(&self.timed, 2), "带时间的标头")?;
        require(token(&self.stack.module) && literal(&self.stack.title), "调用栈标头")?;
        self.evidence.validate()
    }
}

impl Windows {
    fn validate(&self) -> io::Result<()> {
        let channels = limited(&self.channels) && self.channels.iter().all(|(key, value)| token(key) && token(value));
        require(token(&self.module) && channels, "兼容层频道")?;
        let sources = limited(&self.source_levels) && self.source_levels.iter().all(|(name, rule)| token(name) && captures(rule, 1));
        require(sources, "专用文件等级")?;
        require(routes(&self.api, 0) && captures(&self.function, 1), "API 标头")
    }
}

impl Plain {
    fn validate(&self) -> io::Result<()> {
        let fallback = limited(&self.fallback) && self.fallback.iter().all(|(key, value)| token(key) && token(value));
        require(fallback && tagged(&self.targets, 0), "普通文本模块")?;
        let levels = limited(&self.level_overrides) && self.level_overrides.iter().all(|(key, rule)| token(key) && captures(rule, 1));
        require(levels && captures(&self.level, 1), "普通文本等级")?;
        require(self.trace_aliases.len() <= MAX_RULES && self.trace_aliases.iter().all(|name| token(name)), "跟踪等级别名")
    }
}

// 只有普通整行声明支持直接追加初始化证据；API 走独立的证据协议。
fn routes(list: &[Tagged], groups: usize) -> bool {
    tagged(list, groups) && list.iter().all(|rule| !rule.initialization)
}

// 记录目标的模块名采用稳定标识，捕获数量由标头类型决定。
fn tagged(list: &[Tagged], groups: usize) -> bool {
    (1..=MAX_RULES).contains(&list.len()) && list.iter().all(|rule| token(&rule.module) && captures(&rule.pattern, groups))
}

pub(super) fn limited<T>(values: &BTreeMap<String, T>) -> bool {
    values.len() <= MAX_RULES
}

// 各路由类型定义自己的捕获形状，避免运行时猜测哪个表达式分量提供证据。
pub(super) fn captures(pattern: &Pattern, count: usize) -> bool {
    pattern.captures_len() == count + 1
}

// 名称只用于已经定义的日志目标及故障代码，不能传递路径或控制字符。
pub(super) fn token(value: &str) -> bool {
    (1..=96).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

pub(super) fn literal(value: &str) -> bool {
    (1..=96).contains(&value.len()) && value.bytes().all(|byte| byte.is_ascii_alphanumeric() || b":._+ -".contains(&byte))
}

pub(super) fn require(valid: bool, field: &str) -> io::Result<()> {
    if valid {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::InvalidData, format!("运行模块 {MODULE} 的{field}声明无效")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_oversized_and_invalid_patterns() {
        // 候选资源在创建进程前拒绝空匹配、超出预算以及无法编译的表达式。
        for source in [String::from(".*"), "a".repeat(513), String::from("(")] {
            let result = Pattern::try_from(source);
            assert!(result.is_err());
        }
    }

    // 单组或多组叠加都可能在编译匹配式前超出发布模块的结构预算。
    #[test]
    fn bounds_each_group_and_the_full_document_before_compilation() {
        let rule = toml::Value::String("fixture".into());
        let oversized = toml::Value::Array(vec![rule.clone(); MAX_RULES + 1]);
        let allowed = toml::Value::Array(vec![rule; MAX_RULES]);
        let combined = toml::Value::Array(vec![allowed.clone(); MAX_RULES]);
        for (input, expected) in [(&allowed, true), (&oversized, false), (&combined, false)] {
            let mut budget = MAX_NODES;
            assert_eq!(within_budget(input, &mut budget), expected);
        }
    }
}
