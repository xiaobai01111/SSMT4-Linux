//! 只替换匹配值在原文本中的字节范围，
//! 保留其他字段、注释及换行。

use super::{
    invalid,
    model::{Action, Format, Match},
};
use serde_json::{Value, value::RawValue};
use std::{collections::BTreeMap, io, ops::Range};

// 数字键只作数组下标。字符串形式的数字仍是对象字段名。
fn index(key: &Value) -> io::Result<usize> {
    key.as_u64().and_then(|i| usize::try_from(i).ok()).ok_or_else(|| invalid("数组下标必须为非负整数"))
}

fn json_child<'a>(raw: &'a RawValue, key: &Value) -> io::Result<&'a RawValue> {
    // 借用 RawValue 的子串，
    // 原始缩进、转义和字段顺序都留在输入中。
    let found = match key.as_str() {
        Some(field) => {
            let object: BTreeMap<String, &RawValue> = serde_json::from_str(raw.get())?;
            let value = object.get(field);
            value.copied()
        }
        None => {
            let array: Vec<&RawValue> = serde_json::from_str(raw.get())?;
            let value = array.get(index(key)?);
            value.copied()
        }
    };
    found.ok_or_else(|| invalid(format!("字段不存在 {key}")))
}

fn json_range(input: &str, keys: &[Value], from: Option<&Value>) -> io::Result<Range<usize>> {
    // 使用借用的原始值定位替换范围，
    // 带转义的键仍按解码后的字段名匹配。
    let root: &RawValue = serde_json::from_str(input.strip_prefix('\u{feff}').unwrap_or(input))?;
    let leaf = keys.iter().try_fold(root, json_child)?.get();
    if let Some(from) = from
        && serde_json::from_str::<Value>(leaf)? != *from
    {
        return Err(invalid("字段原值不符"));
    }
    let offset = leaf.as_ptr() as usize - input.as_ptr() as usize;
    Ok(offset..offset + leaf.len())
}

fn toml_range(input: &str, keys: &[Value], from: Option<&Value>) -> io::Result<Range<usize>> {
    use toml::de::DeTable;
    // 解析器返回 UTF-8 字节偏移，
    // 含中文或多行字符串时也不必重新排版。
    let root = DeTable::parse(input).map_err(invalid)?;
    let first = keys[0].as_str().ok_or_else(|| invalid("TOML 根字段须为字符串"))?;
    let field = root.get_ref().get(first);
    let mut node = field.ok_or_else(|| invalid(format!("字段不存在 {first}")))?;
    for key in &keys[1..] {
        let child = match key.as_str() {
            Some(name) => node.get_ref().get(name),
            None => node.get_ref().get(index(key)?),
        };
        node = child.ok_or_else(|| invalid(format!("字段不存在 {key}")))?;
    }
    // 仅接受可作为独立赋值的叶值，
    // 不会把普通表头的跨度当成一个内联值。
    checked_range(input, node.span(), from)
}

fn checked_range(input: &str, range: Range<usize>, from: Option<&Value>) -> io::Result<Range<usize>> {
    let table: toml::Table = toml::from_str(&format!("v = {}", &input[range.clone()])).map_err(invalid)?;
    if let Some(from) = from
        && serde_json::to_value(&table["v"])? != *from
    {
        return Err(invalid("字段原值不符"));
    }
    Ok(range)
}

fn set(input: &str, (format, keys): (Format, &[Value]), (from, to): (Option<&Value>, &Value)) -> io::Result<String> {
    if keys.is_empty() {
        return Err(invalid("字段路径不能为空"));
    }
    let (range, replacement) = match format {
        Format::Json => (json_range(input, keys, from)?, serde_json::to_string(to)?),
        Format::Toml => (toml_range(input, keys, from)?, toml::Value::try_from(to).map_err(invalid)?.to_string()),
    };
    // 只有既有字段能到这里；缺失或校验失败时不生成半份正文。
    let mut out = input.to_owned();
    out.replace_range(range, &replacement);
    Ok(out)
}

fn whole_lines(input: &str, from: &str, to: &str) -> (usize, String) {
    let mut hits = 0;
    let mut result = String::new();
    for line in input.split_inclusive('\n') {
        // 只比较本行正文，写回时逐行保留原始终止符。
        let body = line.strip_suffix("\r\n").or_else(|| line.strip_suffix('\n')).unwrap_or(line);
        if body == from {
            hits += 1;
            result.push_str(to);
            result.push_str(&line[body.len()..]);
        } else {
            result.push_str(line);
        }
    }
    (hits, result)
}

fn replace(input: &str, (mode, count): (Match, usize), (from, to): (&str, &str)) -> io::Result<String> {
    if count == 0 || from.is_empty() {
        return Err(invalid("替换次数或原文无效"));
    }
    let (hits, out) = match mode {
        Match::Literal => (input.matches(from).count(), input.replace(from, to)),
        Match::WholeLine => whole_lines(input, from, to),
    };
    // 按作者声明的次数验收，字段重复或版本漂移时保留用户文件。
    if hits != count {
        return Err(invalid("文本命中次数不符"));
    }
    Ok(out)
}

pub(super) fn apply(rule: &Action, input: &str) -> io::Result<String> {
    match rule {
        Action::SetField { format, key_path, from, to, .. } => set(input, (*format, key_path), (from.as_ref(), to)),
        Action::ReplaceText { mode, expected_matches, from, to, .. } => replace(input, (*mode, *expected_matches), (from, to)),
        _ => Err(invalid("文件修改动作无效")),
    }
}
