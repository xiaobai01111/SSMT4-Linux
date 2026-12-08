//! 检查回执只展示变化的字段名和要重新配置的角色，不带私人路径、收藏值或凭据。
use serde_json::{Map, Value};
use std::collections::BTreeSet;

// 两个世代都可能省略凭据：取双方角色的并集，避免恢复时漏掉重新配置提示。
pub(in crate::server::metadata) fn roles(a: Option<&Value>, b: Option<&Value>) -> Vec<String> {
    a.into_iter()
        .chain(b)
        .filter_map(|v| v["needsConfiguration"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(str::to_owned)
        .collect()
}

type Section<'a> = Option<&'a Map<String, Value>>;

fn differences<'a>(a: Section<'a>, b: Section<'a>) -> impl Iterator<Item = &'a String> {
    // 先找旧侧缺失或变化的字段，再取仅当前侧存在的字段，各键只产生一次。
    // 键不存在和显式 null 必须区分，回执不能把一次清空误作无变化。
    let changed = a.into_iter().flatten().filter_map(move |(key, old)| {
        let current = b.and_then(|o| o.get(key));
        (current != Some(old)).then_some(key)
    });
    let added = b.into_iter().flatten().filter_map(move |(key, _)| {
        let known = a.is_some_and(|o| o.contains_key(key));
        (!known).then_some(key)
    });
    changed.chain(added)
}

fn display_field(key: &String, (a, b): (Section<'_>, Section<'_>), fields: &mut Vec<String>) {
    // 只展开已知结构化设置域；数组等业务值即使发生变化也不逐项展示。
    if !matches!(key.as_str(), "fields" | "policy" | "options" | "profile") {
        fields.push(key.clone());
        return;
    }
    let old = a.and_then(|o| o.get(key)).and_then(Value::as_object);
    let current = b.and_then(|o| o.get(key)).and_then(Value::as_object);
    fields.extend(differences(old, current).map(|sub| format!("{key}.{sub}")));
}

pub(in crate::server::metadata) fn changed_fields(kind: &str, a: Option<&Value>, b: Option<&Value>) -> Vec<String> {
    // 版本和游戏身份已由报告键绑定，不把其变化当作用户可合并的配置字段。
    let (a, b) = (a.and_then(Value::as_object), b.and_then(Value::as_object));
    let mut fields = Vec::new();
    for key in differences(a, b)
        .filter(|key| key.as_str() != "formatVersion" && (kind != super::super::personal::PROFILE || key.as_str() != "gameId"))
    {
        display_field(key, (a, b), &mut fields);
    }
    // 回执使用稳定顺序。扩展字段的字面名称也可能与展开后的名称相同。
    fields.sort_unstable();
    fields.dedup();
    fields
}

/// 角色是诊断信息，不是可用的恢复值；角色变化不能授权覆盖当前凭据。
pub(in crate::server::metadata) fn equivalent(a: Option<&Value>, b: Option<&Value>) -> bool {
    equivalent_values(a, b, false)
}

// 新投影以 SQLite 的键为准；只允许对应的旧归档省略身份，不能忽略冲突的显式标识。
pub(in crate::server::metadata) fn equivalent_for((kind, key): (&str, &str), (actual, archived): (Option<&Value>, Option<&Value>)) -> bool {
    if kind != super::super::personal::PROFILE {
        return equivalent(actual, archived);
    }
    if actual.is_some_and(|value| value["gameId"].as_str() != Some(key)) {
        return false;
    }
    if archived.and_then(|value| value.get("gameId")).is_some_and(|id| id.as_str() != Some(key)) {
        return false;
    }
    equivalent_values(actual, archived, archived.is_some_and(legacy_profile))
}

fn legacy_profile(value: &Value) -> bool {
    let Some(fields) = value.as_object() else { return false };
    // 只识别原始归档形状；不能让缺身份的新结构获得旧格式兼容。
    !fields.contains_key("gameId")
        && fields.len() == 2 + usize::from(fields.contains_key("needsConfiguration"))
        && value["formatVersion"].as_u64() == Some(1)
        && value["profile"].is_object()
}

fn equivalent_values(a: Option<&Value>, b: Option<&Value>, keyless_profile: bool) -> bool {
    if a == b {
        return true;
    }
    let (Some(a), Some(b)) = (a.and_then(Value::as_object), b.and_then(Value::as_object)) else {
        return false;
    };
    // 只有归档明确略去凭据时，才接纳其留下的空启动结构。
    let redacted = a.contains_key("needsConfiguration") || b.contains_key("needsConfiguration");
    differences(Some(a), Some(b)).all(|key| match key.as_str() {
        "needsConfiguration" => true,
        "gameId" => keyless_profile,
        "profile" => redacted && same_public_profile(a, b),
        _ => false,
    })
}

fn same_public_profile(a: &Map<String, Value>, b: &Map<String, Value>) -> bool {
    let left = a.get("profile").and_then(Value::as_object);
    let right = b.get("profile").and_then(Value::as_object);
    let (Some(a), Some(b)) = (left, right) else { return false };
    // 现场仅有私密 env/args 时，保留凭据会使脱敏读数多出空 launch；其他非空字段仍须逐一相等。
    let public = |(key, v): &(&String, &Value)| key.as_str() != "launch" || !v.as_object().is_some_and(Map::is_empty);
    a.iter().filter(public).eq(b.iter().filter(public))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::metadata::personal::PROFILE;
    use serde_json::json;

    #[test]
    fn keyless_profile_compatibility_only_applies_to_the_expected_game() {
        let [live, legacy, foreign, different] = [
            json!({"formatVersion":1,"gameId":"selected","profile":{"info":{"name":"same"}}}),
            json!({"formatVersion":1,"profile":{"info":{"name":"same"}}}),
            json!({"formatVersion":1,"gameId":"another","profile":{"info":{"name":"same"}}}),
            json!({"formatVersion":1,"profile":{"info":{"name":"different"}}}),
        ];
        let cases = [
            (&live, &legacy, true),
            (&legacy, &live, false),
            (&live, &foreign, false),
            (&foreign, &legacy, false),
            (&live, &different, false),
        ];
        for (actual, archived, expected) in cases {
            assert_eq!(equivalent_for((PROFILE, "selected"), (Some(actual), Some(archived))), expected);
        }
    }
}
