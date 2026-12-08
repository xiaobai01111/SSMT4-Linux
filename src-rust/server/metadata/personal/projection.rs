//! 独立版本的恢复载荷只保留逻辑值与凭据角色，不能从其重建私有字段。

use super::{
    credentials, invalid,
    rows::{Kind, enabled},
};
use crate::server::{game_launch::profile, migoto::Options};
use serde_json::{Map, Value};
use std::io;

pub(super) fn project(kind: Kind, key: &str, text: &str) -> io::Result<(Value, u8)> {
    match kind {
        Kind::Proton => Ok(envelope((kind, None), key.into(), 0)),
        Kind::Global => Ok(envelope((kind, None), enabled(text)?.into(), 0)),
        Kind::Profile => project_profile(key, text),
        Kind::Importer => project_importer(text),
    }
}

fn envelope((kind, game_id): (Kind, Option<&str>), value: Value, roles: u8) -> (Value, u8) {
    let mut payload = Map::from_iter([("formatVersion".into(), 1.into()), (kind.archive_field().into(), value)]);
    // 保持角色排序稳定：同份配置的恢复摘要不受 SQL 行顺序影响。
    if roles != 0 {
        let names = credentials::ROLES.into_iter().filter(|(flag, _)| roles & flag != 0).map(|(_, role)| Value::from(role)).collect();
        payload.insert("needsConfiguration".into(), Value::Array(names));
    }
    // 游戏归属取自 SQLite 行键，原 JSON 不能指定另一个归档身份。
    if let Some(id) = game_id {
        payload.insert("gameId".into(), id.into());
    }
    (Value::Object(payload), roles)
}

pub(super) fn project_profile(key: &str, text: &str) -> io::Result<(Value, u8)> {
    // 解析复用业务字段约束，但不调用写入或部署入口。
    let mut public = profile::recovery_parse(text)?;
    let roles = credentials::profile_secrets(public.as_object_mut().ok_or_else(invalid)?, None);
    Ok(envelope((Kind::Profile, Some(key)), public, roles))
}

fn project_importer(text: &str) -> io::Result<(Value, u8)> {
    // 投影不会存放需重新配置的参数值，也不会制造默认参数代替它。
    let mut options = Options::recovery_parse(text)?;
    let denied = credentials::sensitive_arguments(&options.arguments);
    if denied {
        options.arguments.clear();
    }
    let omitted = options.arguments.is_empty();
    let mut public = serde_json::to_value(options)?;
    // 源表要求参数为字符串，投影省略空参数或含凭据的整段参数。
    if omitted {
        let fields = public.as_object_mut().ok_or_else(invalid)?;
        fields.remove_entry("arguments");
    }
    Ok(envelope((Kind::Importer, None), public, u8::from(denied) * credentials::ARGUMENTS))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn credentials_are_excluded_without_changing_ordinary_profile_values() -> io::Result<()> {
        // 同一业务记录覆盖词首参数、环境变量与带用户信息的 URL 三个角色。
        let text = r#"{"launch":{"args":"--quiet --login-token=not-archived","env":[{"key":"GITHUB_TOKEN","value":"not-archived"},{"key":"DXVK_HUD","value":"fps"}]},"info":{"url":"https://bob:not-archived@sample.test/a","name":"demo"},"https://bob:not-archived@sample.test/key":true}"#;
        let (value, _) = project_profile("demo", text)?;
        assert_eq!(
            value,
            json!({"formatVersion":1,"gameId":"demo","needsConfiguration":["environment","arguments","fields"],"profile":{"launch":{"env":[{"key":"DXVK_HUD","value":"fps"}]},"info":{"name":"demo"}}})
        );
        assert!(!value.to_string().contains("not-archived"));
        Ok(())
    }
}
