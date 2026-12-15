//! 固定的环境值合成操作，只消费已经校验的运行档案和本次文件快照。
use super::{Condition, Inputs, invalid, valid_name};
use serde::Deserialize;
use serde_json::Value;
use std::{collections::BTreeMap, io};

type Choices = BTreeMap<String, String>;

// 两种来源都按 type 严格解码。环境文字和选项投影各自负责检查自己能使用的输入。
#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum Source {
    Context(Context),
    Setting(Setting),
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Context {
    // 常量可有意写入空字符串。字段值为空则不覆盖用户已有环境。
    Text {
        text: String,
    },
    File {
        name: String,
        #[serde(default)]
        optional: bool,
    },
    // 同一组条件可以同时控制一对互斥的布尔变量。
    Flag {
        any: Vec<Condition>,
        #[serde(default)]
        invert: bool,
    },
    RemovePath {
        leaf: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Setting {
    Field {
        path: String,
    },
    // 同一标识符可以为多个消费端添加不同前缀，默认值只在字段留空时生效。
    Id {
        path: String,
        label: String,
        #[serde(default)]
        prefix: String,
        #[serde(default)]
        fallback: String,
    },
    // 未映射的值保留上游环境，可用于自动模式。
    Map {
        path: String,
        values: Choices,
    },
    Rounded {
        path: String,
        pattern: String,
    },
    // 只有模式存在于映射中时，才从旧标志列表中移除互斥项。
    Tokens {
        path: String,
        mode: String,
        remove: Vec<String>,
        values: Choices,
    },
}

impl Source {
    pub(super) fn valid(&self, template: &Value) -> bool {
        match self {
            Self::Context(expr) => expr.valid(template),
            Self::Setting(expr) => expr.valid(template),
        }
    }

    // 只向计算器传入当前键的旧值。不同键之间无法读取、转发或展开彼此的内容。
    pub(super) fn resolve(&self, input: &Inputs<'_>, previous: &str) -> io::Result<Option<String>> {
        let output = match self {
            Self::Context(expr) => expr.evaluate(input, previous),
            Self::Setting(expr) => expr.evaluate(input, previous)?,
        };
        // 继承环境和值快照可能独立于档案提供，应对最终交付的字符串复核一次。
        if output.as_ref().is_some_and(|s| s.contains('\0')) {
            return Err(invalid());
        }
        Ok(output)
    }
}

impl Context {
    fn valid(&self, template: &Value) -> bool {
        match self {
            Self::Text { text } => clean(text),
            Self::File { name, .. } => valid_name(name),
            Self::Flag { any, .. } => valid_flag(template, any),
            Self::RemovePath { leaf } => filename(leaf),
        }
    }

    fn evaluate(&self, input: &Inputs<'_>, previous: &str) -> Option<String> {
        match self {
            Self::Text { text } => Some(text.clone()),
            Self::File { name, optional } => file(input.files, name, *optional),
            Self::Flag { any, invert } => Some(input.flag(any, *invert)),
            Self::RemovePath { leaf } => Some(remove_path(previous, leaf)),
        }
    }
}

// 即使某一组规则在本机没有启用，也要先检查引用。
impl Setting {
    fn valid(&self, template: &Value) -> bool {
        match self {
            Self::Field { path } => is_text(template, path),
            Self::Id { path, label, prefix, fallback } => valid_id(template, path, (label, prefix, fallback)),
            Self::Map { path, values } => valid_map(template, path, values),
            Self::Rounded { path, pattern } => valid_pattern(template, path, pattern),
            Self::Tokens { path, mode, remove, values } => valid_list(template, (path, mode), (remove, values)),
        }
    }

    fn evaluate(&self, input: &Inputs<'_>, previous: &str) -> io::Result<Option<String>> {
        let value = match self {
            Self::Field { path } => nonempty(input.field(path)),
            Self::Id { path, label, prefix, fallback } => return identity(input.field(path), label, (prefix, fallback)),
            Self::Map { path, values } => values.get(input.field(path)).cloned(),
            Self::Rounded { path, pattern } => rounded(input.runtime.pointer(path), pattern),
            Self::Tokens { path, mode, remove, values } => tokens((input.field(path), previous), remove, values.get(input.field(mode))),
        };
        Ok(value)
    }
}

impl Inputs<'_> {
    // 档案经过模板校验，原生投影中未选择的字段不会意外复制默认兼容层值。
    fn field(&self, path: &str) -> &str {
        self.runtime.pointer(path).and_then(Value::as_str).unwrap_or_default()
    }

    // 互斥项先计算统一的启用条件，再反转所需的一侧，避免生成两个启用值。
    fn flag(&self, any: &[Condition], invert: bool) -> String {
        let on = any.iter().any(|test| test.matches(self.runtime));
        u8::from(on != invert).to_string()
    }
}

fn is_text(template: &Value, path: &str) -> bool {
    template.pointer(path).is_some_and(Value::is_string)
}

fn valid_id(template: &Value, path: &str, (label, prefix, fallback): (&str, &str, &str)) -> bool {
    is_text(template, path) && !label.is_empty() && [label, prefix, fallback].into_iter().all(clean)
}

fn valid_flag(template: &Value, conditions: &[Condition]) -> bool {
    !conditions.is_empty() && conditions.iter().all(|condition| condition.valid(template))
}

fn filename(leaf: &str) -> bool {
    clean(leaf) && !leaf.is_empty() && !leaf.contains(['/', ':']) && !leaf.contains(char::is_whitespace)
}

fn valid_list(template: &Value, (path, mode): (&str, &str), (remove, values): (&[String], &Choices)) -> bool {
    // 替换项也必须属于可移除项，确保后续切换不会积累互斥标志。
    let replaceable = values.values().all(|value| remove.contains(value));
    is_text(template, path) && valid_map(template, mode, values) && replaceable
}

// 限制每个声明值的长度，避免一次应用到多个变量时无界扩展。
fn clean(text: &str) -> bool {
    text.len() <= 4096 && !text.contains('\0')
}

fn valid_map(template: &Value, path: &str, values: &Choices) -> bool {
    is_text(template, path) && !values.is_empty() && values.iter().all(|(key, value)| clean(key) && clean(value))
}

fn valid_pattern(template: &Value, path: &str, pattern: &str) -> bool {
    template.pointer(path).is_some_and(Value::is_number) && clean(pattern) && pattern.contains("{}")
}

fn nonempty(text: &str) -> Option<String> {
    (!text.is_empty()).then(|| text.to_owned())
}

fn file(files: &Value, name: &str, optional: bool) -> Option<String> {
    // 单独查询环境时允许尚未解析目录。已登记的路径由宿主在准备工具阶段复核。
    let path = files[name].as_str().unwrap_or_default();
    (!optional || !path.is_empty()).then(|| path.to_owned())
}

// 不能把十进制标识符截短，或把带前导零的用户输入悄悄改写成另一个标识符。
fn identity(id: &str, label: &str, (prefix, fallback): (&str, &str)) -> io::Result<Option<String>> {
    let id = id.trim();
    if !id.is_empty() && (id.starts_with(['0', '+']) || id.parse::<u32>().is_err()) {
        return Err(io::Error::other(format!("{label} 必须是有效的正整数。")));
    }
    let selected = if id.is_empty() { fallback } else { id };
    Ok((!selected.is_empty()).then(|| format!("{prefix}{selected}")))
}

// 零代表不限制，正小数向最近整数取整后至少为一。只代入数字，不解释其它模板语法。
fn rounded(value: Option<&Value>, pattern: &str) -> Option<String> {
    let n = value?.as_f64().filter(|v| *v > 0.0)?;
    Some(pattern.replace("{}", &n.round().max(1.0).to_string()))
}

// 仅能从现有路径表按文件名删除项目，保留其它条目的顺序。
fn remove_path(previous: &str, leaf: &str) -> String {
    previous
        .split(|c: char| c == ':' || c.is_whitespace())
        .filter(|s| !s.is_empty() && s.rsplit('/').next() != Some(leaf))
        .collect::<Vec<_>>()
        .join(":")
}

fn tokens((custom, previous): (&str, &str), remove: &[String], replacement: Option<&String>) -> Option<String> {
    // 未设置手工列表时继承上游标志，只有显式选择才清除冲突项。
    let base = if custom.is_empty() { previous } else { custom };
    // 兼容用户使用逗号、分号或空白混合分隔。输出只使用单一规范分隔符。
    let mut result: Vec<_> = base.split([',', ';']).flat_map(str::split_whitespace).collect();
    if let Some(item) = replacement {
        result.retain(|flag| !remove.iter().any(|old| old == flag));
        result.push(item);
    }
    nonempty(&result.join(","))
}
