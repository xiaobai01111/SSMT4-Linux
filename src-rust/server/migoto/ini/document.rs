//! 只改首个同名节中的首个同名键。未知行、重复键和混合换行均按原文保留。
use std::collections::{BTreeMap, HashSet};

pub(super) use crate::server::migoto::tool_settings::Sections as Settings;

fn trim(s: &str) -> &str {
    s.trim_matches([' ', '\t', '\r', '\n'])
}

// 以第一个等号分隔，行内的分号及等号均属于值。
fn option(line: &str) -> Option<(&str, &str)> {
    let line = trim(line);
    if line.starts_with([';', '#']) {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((trim(key), trim(value)))
}

// 允许标题后带注释，方括号内的空白仍属于节名。
fn header(line: &str) -> Option<&str> {
    let rest = line.trim_start_matches([' ', '\t', '\r']).strip_prefix('[')?;
    Some(rest.split_once(']')?.0)
}

// Include 以原键拼写为单位保留最后一个值。不同大小写的键可以同时贡献排除模式。
fn patterns(lines: &[&str]) -> Vec<String> {
    // 排除模式不执行任何外部表达式，只用于文件名筛选。
    let mut values = BTreeMap::new();
    for (key, value) in lines.iter().filter_map(|line| option(line)) {
        if key.eq_ignore_ascii_case("exclude_recursive") {
            values.insert(key, value);
        }
    }
    values.values().flat_map(|value| value.split(';').map(|part| part.trim_start().to_lowercase())).collect()
}

// 无行尾与 LF、CRLF 是三种不同的格式。
fn ending(line: &str) -> &'static str {
    if line.ends_with("\r\n") {
        "\r\n"
    } else if line.ends_with('\n') {
        "\n"
    } else {
        ""
    }
}

struct Document {
    text: String,
    newline: &'static str,
}

impl Document {
    // 原文末行没有换行时先补充分隔，避免追加的键被拼进旧值。
    fn add(&mut self, line: &str) {
        if !self.text.is_empty() && !self.text.ends_with('\n') {
            self.text.push_str(self.newline);
        }
        self.text.push_str(line);
        self.text.push_str(self.newline);
    }

    fn section(&mut self, lines: &[&str], settings: &[(&str, String)]) {
        // 每个设置只消费一次，已有同值保留原始空白。
        let mut pending = settings.to_vec();
        for line in lines {
            let Some((key, old)) = option(line) else {
                self.text.push_str(line);
                continue;
            };
            let Some(index) = pending.iter().position(|(k, _)| key.eq_ignore_ascii_case(k)) else {
                self.text.push_str(line);
                continue;
            };
            let (_, value) = pending.remove(index);
            if old == value {
                self.text.push_str(line);
            } else {
                self.text.push_str(&format!("{key} = {value}{}", ending(line)));
            }
        }
        // 缺少的键按设置中声明的顺序追加，空白行仍归属于原节。
        for (key, value) in pending {
            self.add(&format!("{key} = {value}"));
        }
    }
}

// 附加默认节时沿用首行换行符，已存在的行各自保留原行尾。
fn finish(doc: &mut Document, settings: Settings, seen: HashSet<String>) {
    for (name, fields) in settings {
        if seen.contains(&name.to_ascii_lowercase()) {
            continue;
        }
        doc.add(&format!("[{name}]"));
        doc.section(&[], &fields);
    }
}

fn new_document(text: &str) -> Document {
    let newline = if text.split_inclusive('\n').next().is_some_and(|line| line.ends_with("\r\n")) { "\r\n" } else { "\n" };
    Document { text: String::with_capacity(text.len()), newline }
}

pub(super) fn render(text: &str, settings: Settings) -> (String, Vec<String>) {
    // 包含行尾分割，避免在保存时统一替换换行符。
    let lines = text.split_inclusive('\n').collect::<Vec<_>>();
    let mut doc = new_document(text);
    // 后续重名节不再参与匹配，其内容逐行复制。
    let mut seen = HashSet::new();
    let mut exclude = vec![];
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        doc.text.push_str(line);
        index += 1;
        let Some(name) = header(line).map(str::to_ascii_lowercase) else { continue };
        if !seen.insert(name.clone()) {
            continue;
        }
        // 包含未知节在内的每个标题都是上一节的结束边界。
        let start = index;
        index += lines[start..].iter().take_while(|line| header(line).is_none()).count();
        let body = &lines[start..index];
        // 仅第一个 Include 影响扫描范围。
        if name == "include" {
            exclude = patterns(body);
        }
        let matching = settings.iter().find(|(key, _)| name.eq_ignore_ascii_case(key));
        doc.section(body, matching.map_or(&[], |(_, items)| items.as_slice()));
    }
    finish(&mut doc, settings, seen);
    (doc.text, exclude)
}
