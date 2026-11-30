//! 认证字段只记录角色。还原时如有现用凭据，只允许留在同一个来源中。

use super::configuration;
use serde_json::{Map, Value};
use std::io;

// 缺少能安全保留的认证信息时，由用户补配而不是发布部分可用的来源。
pub(super) fn unavailable() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Credentials must be configured separately before this resource can be restored")
}

fn private_value(key: &str, value: &Value) -> bool {
    match value {
        Value::String(value) => configuration::private_field(key, value),
        Value::Array(values) => values.iter().any(|value| private_value(key, value)),
        _ => false,
    }
}

// URL 既可能是字段值，也可能是来源映射的动态键。
fn private_key(key: &str) -> bool {
    configuration::credential_key(key) || configuration::credential_url(key)
}

fn field_secret(key: &str, value: &Value) -> bool {
    private_key(key) || private_value(key, value)
}

fn redact_object(table: &mut Map<String, Value>, role: &str, excluded: &mut Vec<String>) {
    table.retain(|key, entry| {
        // TOML/JSON 的动态键也可能是认证 URL，诊断不能间接暴露它。
        let name = if configuration::credential_url(key) { "authenticated key" } else { key };
        let child = format!("{role}/{name}");
        if field_secret(key, entry) {
            excluded.push(child);
            return false;
        }
        redact(entry, &child, excluded);
        true
    });
}

// 认证参数可能分为多个数组元素；有这种标记时排除整个字段，不拆出部分参数。
pub(in crate::server) fn redact(value: &mut Value, role: &str, excluded: &mut Vec<String>) {
    match value {
        Value::Object(table) => redact_object(table, role, excluded),
        Value::Array(array) => array.iter_mut().enumerate().for_each(|(i, entry)| {
            redact(entry, &format!("{role}/{i}"), excluded);
        }),
        Value::String(text) if configuration::credential_url(text) => {
            excluded.push(role.into());
            *value = Value::Null;
        }
        _ => (),
    }
}

// 导回前对整个载荷再次检查；不能信任随恢复值存储的排除角色清单。
pub(super) fn contains_secret(value: &Value) -> bool {
    match value {
        Value::String(value) => configuration::credential_url(value),
        Value::Object(map) => map.iter().any(|(key, entry)| field_secret(key, entry) || contains_secret(entry)),
        Value::Array(array) => array.iter().any(contains_secret),
        _ => false,
    }
}

// 对比的是可公开的端点字段，有凭据的字段不会作为已归档端点参与比对。
fn endpoint(key: &str, value: &Value) -> bool {
    (key.ends_with("url") || matches!(key, "host" | "repo" | "provider")) && !field_secret(key, value)
}

// 不能把当前端点的认证信息带到另一个仓库或主机，即使来源名称未变。
fn same_endpoint(desired: &Map<String, Value>, current: &Map<String, Value>) -> bool {
    // 双向匹配也禁止新增或删去公开端点字段后继续使用原凭据。
    let current_matches = current.iter().filter(|(key, value)| endpoint(key, value)).all(|(key, value)| desired.get(key) == Some(value));
    current_matches && desired.iter().filter(|(key, value)| endpoint(key, value)).all(|(key, value)| current.get(key) == Some(value))
}

// 同名字段冲突时不能以归档值覆盖活动凭据，也不能用凭据替换明示值。
fn merge_field(desired: &mut Map<String, Value>, key: String, entry: Value) -> io::Result<()> {
    if field_secret(&key, &entry) {
        if desired.contains_key(&key) {
            return Err(unavailable());
        }
        desired.insert(key, entry);
    } else if contains_secret(&entry) {
        merge_credentials(desired.get_mut(&key).ok_or_else(unavailable)?, entry)?;
    }
    Ok(())
}

fn merge_table(desired: &mut Map<String, Value>, current: Map<String, Value>) -> io::Result<()> {
    if current.iter().any(|(key, value)| field_secret(key, value)) && !same_endpoint(desired, &current) {
        return Err(unavailable());
    }
    current.into_iter().try_for_each(|(key, entry)| merge_field(desired, key, entry))
}

// 数组允许重排；凭据只能按唯一匹配的稳定 ID（旧格式可能只有 name）合并。
fn matching_source<'a>(desired: &'a mut [Value], entry: &Value) -> io::Result<&'a mut Value> {
    let (name, id) = ["id", "name"].into_iter().find_map(|key| entry[key].as_str().map(|id| (key, id))).ok_or_else(unavailable)?;
    let mut matched = desired.iter_mut().filter(|target| target[name].as_str() == Some(id));
    let target = matched.next().ok_or_else(unavailable)?;
    if matched.next().is_some() {
        return Err(unavailable());
    }
    Ok(target)
}

// 没有认证信息的现用项无需匹配，归档可以合法增删或重排这些来源。
fn merge_sources(desired: &mut [Value], current: Vec<Value>) -> io::Result<()> {
    for entry in current.into_iter().filter(contains_secret) {
        let target = matching_source(desired, &entry)?;
        let from = entry.as_object().ok_or_else(unavailable)?;
        let to = target.as_object().ok_or_else(unavailable)?;
        if !same_endpoint(to, from) {
            return Err(unavailable());
        }
        merge_credentials(target, entry)?;
    }
    Ok(())
}

// 只有结构相容时才能定位原凭据；对象、数组和标量不可互相替代。
pub(in crate::server) fn merge_credentials(desired: &mut Value, current: Value) -> io::Result<()> {
    if !contains_secret(&current) {
        return Ok(());
    }
    match (desired, current) {
        (Value::Object(desired), Value::Object(current)) => merge_table(desired, current),
        (Value::Array(desired), Value::Array(current)) => merge_sources(desired, current),
        _ => Err(unavailable()),
    }
}
