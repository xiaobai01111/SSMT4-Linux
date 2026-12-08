//! 凭据只在现场 JSON 中保留，恢复载荷只记录需要重新配置的字段角色。
//! 角色名写入独立格式，恢复前会检查角色，但不会要求或尝试补造凭据。

use regex::Regex;
use serde_json::{Map, Value};
use std::sync::LazyLock;

const ENVIRONMENT: u8 = 1;
pub(super) const ARGUMENTS: u8 = 2;
const FIELDS: u8 = 4;
pub(super) const ROLES: [(u8, &str); 3] = [(ENVIRONMENT, "environment"), (ARGUMENTS, "arguments"), (FIELDS, "fields")];

type Fields = Map<String, Value>;

// 保留业务允许的扩展字段；这里只识别声明过的凭据名称及常见键尾。
fn credential_name(name: &str) -> bool {
    static ROLE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(concat!(
            r"(?i:(?:^|[-_])(?:token|secret|password|passwd|api[-_]?key|private[-_]?key|credentials?|",
            r"cookie|authorization|access[-_]?key|auth|signature|sig)$)|",
            r"(?:[a-z0-9])(?:Token|Secret|Password|Passwd|ApiKey|PrivateKey|Credentials?|Cookie|Authorization|AccessKey|Signature)$",
        ))
        .expect("内置凭据字段表达式无效")
    });
    super::super::configuration::credential_key(name) || ROLE.is_match(name)
}

fn authenticated_url(text: &str) -> bool {
    if !text.contains("://") {
        return false;
    }
    // URL 可嵌在参数或自由文本里；用户信息不能跟随这些字段进入恢复包。
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s'"<>]+"#).expect("内置 URL 表达式无效"));
    URL.find_iter(text).any(|part| {
        let text = part.as_str();
        let authority = text.split_once("://").map_or("", |(_, tail)| tail.split(['/', '?', '#']).next().unwrap_or_default());
        authority.contains('@') || super::super::configuration::credential_url(text)
    })
}

pub(super) fn sensitive_arguments(text: &str) -> bool {
    static FIELD: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?P<flag>--?[a-zA-Z][\w-]*)|(?P<assignment>[a-zA-Z][\w-]*[=:])").expect("内置参数表达式无效"));
    authenticated_url(text)
        || FIELD.captures_iter(text).any(|captures| {
            // 只匹配词首的选项或赋值，普通参数中的连字符不是新参数。
            let token = captures.get(0).expect("正则匹配总有完整捕获");
            let starts_word = text[..token.start()].chars().next_back().is_none_or(|ch| ch.is_whitespace() || matches!(ch, '\'' | '"'));
            starts_word && credential_name(token.as_str().trim_start_matches('-').trim_end_matches(['=', ':']))
        })
}

fn secret_field(key: &str, value: &Value) -> bool {
    // 数组内若混有秘密，整字段保留在现场，避免重排未知扩展的记录。
    credential_name(key)
        || authenticated_url(key)
        || match value {
            Value::String(text) => authenticated_url(text),
            Value::Array(values) => values.iter().any(|v| secret_field("", v)),
            Value::Object(fields) => key.is_empty() && fields.iter().any(|(k, v)| secret_field(k, v)),
            _ => false,
        }
}

#[derive(PartialEq)]
enum Partition {
    Public,
    Filtered,
    Removed,
}

fn fields_secrets(public: &mut Fields, mut saved: Option<&mut Fields>) -> bool {
    let mut found = false;
    public.retain(|key, value| {
        let part = partition_field(key, value, saved.as_deref_mut());
        found |= part != Partition::Public;
        part != Partition::Removed
    });
    found
}

fn partition_field(key: &str, value: &mut Value, saved: Option<&mut Fields>) -> Partition {
    if secret_field(key, value) {
        save_field(saved, key, || std::mem::take(value));
        return Partition::Removed;
    }
    let Some(children) = value.as_object_mut() else {
        return Partition::Public;
    };
    // 扩展对象逐层拆分，避免同组普通设置因包含一项凭据而丢失。
    let mut hidden = Fields::new();
    if !fields_secrets(children, saved.as_ref().map(|_| &mut hidden)) {
        return Partition::Public;
    }
    save_field(saved, key, || Value::Object(hidden));
    if children.is_empty() { Partition::Removed } else { Partition::Filtered }
}

fn save_field(saved: Option<&mut Fields>, key: &str, value: impl FnOnce() -> Value) {
    // 只有还原需要调回原值；单纯扫描不额外构建私有树或复制秘密。
    if let Some(saved) = saved {
        saved.insert(key.into(), value());
    }
}

fn secret_environment(row: &Value) -> bool {
    row["secret"].as_bool() == Some(true)
        || row["sensitive"].as_bool() == Some(true)
        || row["key"].as_str().is_some_and(credential_name)
        || row["value"].as_str().is_some_and(authenticated_url)
}

fn strip_environment(launch: &mut Fields, saved: Option<&mut Fields>) -> bool {
    // 游戏环境字段按实际行判断，不把仅含普通变量的整个列表省略。
    let Some(rows) = launch.get_mut("env").and_then(Value::as_array_mut) else {
        return false;
    };
    let count = rows.len();
    let mut hidden = Vec::new();
    rows.retain_mut(|row| {
        let secret = secret_environment(row);
        if secret && saved.is_some() {
            hidden.push(std::mem::take(row));
        }
        !secret
    });
    let removed = rows.len() != count;
    // 全部被过滤与源文件显式保存空数组不是一回事。
    if removed && rows.is_empty() {
        launch.remove_entry("env");
    }
    save_field(saved.filter(|_| !hidden.is_empty()), "env", || Value::Array(hidden));
    removed
}

fn strip_arguments(launch: &mut Fields, saved: Option<&mut Fields>) -> bool {
    // args 是原样命令文本，无法只移除部分参数而保留等价命令。
    let args = launch.get("args").and_then(Value::as_str);
    if !args.is_some_and(sensitive_arguments) {
        return false;
    }
    if let Some((key, value)) = launch.remove_entry("args") {
        save_field(saved, &key, || value);
    }
    true
}

pub(super) fn profile_secrets(public: &mut Fields, mut saved: Option<&mut Fields>) -> u8 {
    // 先处理 launch 的结构化字段，再递归识别普通扩展字段中的凭据。
    // 扫描只丢弃凭据；还原时才暂存现场凭据，用于不覆盖已有配置。
    let mut launch_secrets = Fields::new();
    let mut roles = 0;
    if let Some(launch) = public.get_mut("launch").and_then(Value::as_object_mut) {
        roles |= u8::from(strip_arguments(launch, saved.as_ref().map(|_| &mut launch_secrets))) * ARGUMENTS;
        roles |= u8::from(strip_environment(launch, saved.as_ref().map(|_| &mut launch_secrets))) * ENVIRONMENT;
    }
    roles |= u8::from(fields_secrets(public, saved.as_deref_mut())) * FIELDS;
    if let Some(saved) = saved.filter(|_| !launch_secrets.is_empty()) {
        let launch = saved.entry("launch").or_insert_with(|| Value::Object(Fields::new()));
        launch.as_object_mut().expect("已验证的启动配置分组").append(&mut launch_secrets);
    }
    roles
}

pub(super) fn merge_private(public: &mut Fields, private: Fields) {
    // 私有值必须来自当前活动库，不从可信副本反向读取。
    for (key, secret) in private {
        match (public.get_mut(&key), secret) {
            (Some(Value::Object(public)), Value::Object(private)) => merge_private(public, private),
            // 环境变量是有序行；现场凭据保留，不以脱敏值覆盖。
            (Some(Value::Array(rows)), Value::Array(mut hidden)) if key == "env" => rows.append(&mut hidden),
            (_, secret) => {
                public.insert(key, secret);
            }
        }
    }
}
