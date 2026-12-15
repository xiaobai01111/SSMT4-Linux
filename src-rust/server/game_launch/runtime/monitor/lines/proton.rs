//! 仅比对从文件起点连续读到的 Proton 首部。重复字段和正文均交由普通解析器。

use super::{Line, is_proton_build, native};
use serde_json::{Value, json};
use std::{collections::HashSet, str::Chars};

const SEPARATOR: &str = "======================";
// 行数过界后不再扫描正文，即使后续再次出现分隔线也不例外。
const LAST_LINE: u8 = 32;
// 首部中的环境字段必须对应资源声明的调试与覆盖项，不接受日志指定的其它变量。
pub(super) fn header_fields() -> Option<[&'static str; 2]> {
    use crate::server::game_launch::runtime::environment;
    Some([&environment::diagnostics().ok()?.debug, &environment::bridge().ok()?.overrides])
}

fn reported(line: &str) -> Option<(&'static str, &str)> {
    if let Some(command) = line.strip_prefix("Command: ") {
        return Some(("command", command));
    }
    let (key, value) = line.strip_prefix("Effective ")?.split_once(": ")?;
    let name = header_fields()?.into_iter().find(|name| *name == key)?;
    Some((name, value))
}

pub(super) struct Header {
    number: u8,
    seen: HashSet<&'static str>,
    expected: Value,
}

impl Header {
    pub(super) fn new(plan: &Value) -> Self {
        // 比对以实际交给进程的值为准，避免复制整个环境或再次读取配置。
        let mut expected = super::header_plan(plan)["env"].take();
        expected["command"] = plan["windowsArgv"].clone();
        Self { number: 0, seen: HashSet::new(), expected }
    }

    pub(super) fn inspect(&mut self, line: &Line<'_>) -> Option<Value> {
        if self.number == LAST_LINE {
            return None;
        }
        self.number += 1;
        let complete = line.visible && line.terminated;
        // 首行必须是完整的分隔线，第二行必须自报 Proton，不从正文重新进入。
        if !self.accepts(line.text, complete) {
            self.number = LAST_LINE;
            return None;
        }
        match self.number {
            1 => None,
            2 => report_build(line.text, complete),
            _ => self.field(line, complete),
        }
    }

    fn accepts(&self, text: &str, complete: bool) -> bool {
        match self.number {
            1 => complete && text == SEPARATOR,
            2 => text.starts_with("Proton: "),
            _ => text != SEPARATOR,
        }
    }

    fn field(&mut self, line: &Line<'_>, complete: bool) -> Option<Value> {
        let (item, value) = reported(line.text)?;
        // 同名字段只有首次出现时允许比对；后面仍可显示普通输出。
        if !self.seen.insert(item) {
            return None;
        }
        // 未终止、截长或含替换字符的字段只说明看到了自报，不能确定内容。
        let comparison = if complete && !value.contains('\u{fffd}') { compare(item, value, &self.expected[item]) } else { "unknown" };
        let mut event = report(format!("Proton 启动自报：{item} {comparison}"), json!({"item": item, "comparison": comparison}));
        if line.visible {
            event["cause"] = native::clean(line.text).into();
        }
        Some(event)
    }
}

fn report(message: String, fields: Value) -> Value {
    json!({"module":"runtime.proton.launch", "event":"proton_report", "level":"INFO", "message": message, "fields": fields})
}

fn report_build(line: &str, complete: bool) -> Option<Value> {
    // 未知版本退回普通输出，不妨碍后续已识别字段的比对。
    let build = line.strip_prefix("Proton: ")?;
    (complete && is_proton_build(build)).then(|| report(line.into(), json!({"item":"build","reportedBuild":build})))
}

fn compare(item: &str, value: &str, expected: &Value) -> &'static str {
    // 区分没有可比对的计划、无法解码原文和确定不一致。
    let same = if item == "command" {
        let (Some(args), Some(original)) = (python_argv(value), expected.as_array()) else {
            return "unknown";
        };
        original == &args
    } else {
        // 自由文本按物理行交付，含换行符的环境变量无法可靠比对。
        if expected.as_str().is_some_and(|text| text.contains(['\r', '\n'])) {
            return "unknown";
        }
        expected == value
    };
    if same { "match" } else { "different" }
}

// Proton 使用 Python repr()。只读引号字符串，不执行表达式或隐式拼接。
fn python_argv(text: &str) -> Option<Vec<String>> {
    let mut rest = text.trim_start().strip_prefix('[')?.trim_matches([' ', '\t']);
    let mut args = Vec::new();
    // 与启动快照允许的最大参数数量保持一致。
    while rest != "]" {
        if args.len() == 128 {
            return None;
        }
        let mut chars = rest.chars();
        args.push(argument(&mut chars)?);
        rest = chars.as_str().trim_start_matches([' ', '\t']);
        if rest != "]" {
            rest = rest.strip_prefix(',')?.trim_start_matches([' ', '\t']);
        }
    }
    Some(args)
}

fn argument(chars: &mut Chars<'_>) -> Option<String> {
    let quote = chars.next().filter(|ch| matches!(ch, '"' | '\''))?;
    let mut result = String::new();
    loop {
        match chars.next()? {
            ch if ch == quote => return Some(result),
            '\\' => result.push(escape(chars)?),
            '\0'..='\x1f' | '\x7f' => return None,
            ch => result.push(ch),
        }
    }
}

fn escape(chars: &mut Chars<'_>) -> Option<char> {
    // 短转义按 Python 的单字符表解码，不接受八进制或任意反斜杠前缀。
    let code = chars.next()?;
    let width = match code {
        'x' => 2,
        'u' => 4,
        'U' => 8,
        _ => return "\\'\"abfnrtv".chars().zip("\\'\"\x07\x08\x0c\n\r\t\x0b".chars()).find_map(|(k, v)| (code == k).then_some(v)),
    };
    // 精确消费指定宽度，后面的普通数字仍属于参数；越界码点视为格式未知。
    let value = (0..width).try_fold(0u32, |acc, _| Some((acc << 4) | chars.next()?.to_digit(16)?))?;
    char::from_u32(value)
}
