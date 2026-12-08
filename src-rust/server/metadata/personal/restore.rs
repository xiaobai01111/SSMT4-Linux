//! 只在离线业务事务中译回逻辑记录，不调用可能启动程序或清部署的业务入口。
//! 损坏原件保全由业务库负责；此处无法验证的字段不参与还原。

use super::{
    Item, PROFILE, credentials, invalid,
    rows::{Kind, Row, Saved},
};
use crate::server::{game_launch::profile, migoto::Options};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::{Map, Value};
use std::io;

type Fields = Map<String, Value>;

// 角色字段只允许固定词汇，不能借诊断字符串把明文凭据带进回执。
fn known_role(role: &Value) -> bool {
    credentials::ROLES.iter().any(|(_, name)| role.as_str() == Some(*name))
}

fn valid_roles(value: &Value) -> bool {
    value.as_array().is_some_and(|roles| roles.iter().all(known_role))
}

fn payload(item: &Item) -> io::Result<&Fields> {
    let fields = item.value.as_object().ok_or_else(invalid)?;
    let roles = fields.get("needsConfiguration");
    let identity = fields.get("gameId");
    // 一份记录只能携带一个业务字段，且凭据角色不是恢复值。
    if item.value["formatVersion"].as_u64() != Some(1)
        || fields.len() != 2 + usize::from(roles.is_some()) + usize::from(identity.is_some())
        || roles.is_some_and(|value| !valid_roles(value))
        || identity.is_some_and(|id| item.kind != PROFILE || id.as_str() != Some(item.key.as_str()))
    {
        return Err(invalid());
    }
    Ok(fields)
}

fn public_profile(value: &Value) -> io::Result<Value> {
    // 先检查可信载荷的字段约束，不能以合并结果掩盖非法载荷。
    let mut profile = profile::recovery_parse(&serde_json::to_string(value)?)?;
    if credentials::profile_secrets(profile.as_object_mut().ok_or_else(invalid)?, None) != 0 {
        return Err(invalid());
    }
    Ok(profile)
}

// 旧的无键兼容只用于比对，历史还原必须携带可核对的游戏身份。
pub(in crate::server::metadata) fn validate_previous_profile(item: &Item) -> io::Result<()> {
    if item.kind != PROFILE {
        return Err(invalid());
    }
    Kind::Profile.row(&item.key)?;
    let fields = payload(item)?;
    let profile = fields.get("profile").ok_or_else(invalid)?;
    if !fields.contains_key("gameId") || public_profile(profile)? != *profile {
        return Err(invalid());
    }
    Ok(())
}

fn profile_text(row: Row<'_>, db: &Connection, value: &Value) -> io::Result<String> {
    let mut public = public_profile(value)?;
    let public = public.as_object_mut().ok_or_else(invalid)?;
    // 损坏现场的整组库另行保全；只有解析成功的现值才参与逻辑合并。
    let live = row.with_text(db, |text| profile::recovery_parse(text).ok())?.flatten();
    if let Some(mut live) = live {
        let mut private = Fields::new();
        credentials::profile_secrets(live.as_object_mut().ok_or_else(invalid)?, Some(&mut private));
        credentials::merge_private(public, private);
    }
    Ok(serde_json::to_string(public)?)
}

// 只借用可信字段；额外参数仅在可信载荷确实省略这一字段时填写。
#[derive(Serialize)]
struct ImporterRestore<'a> {
    #[serde(flatten)]
    fields: &'a Fields,
    #[serde(skip_serializing_if = "Option::is_none")]
    arguments: Option<&'a str>,
}

fn importer_text(row: Row<'_>, db: &Connection, value: &Value) -> io::Result<String> {
    let fields = value.as_object().ok_or_else(invalid)?;
    let current = row.with_text(db, |text| Options::recovery_parse(text).ok())?.flatten();
    // 省略参数时只从现场找回原值；含凭据的现值不能被公开载荷覆盖。
    let arguments = match fields.get("arguments") {
        Some(args) => {
            check_arguments(args, current.as_ref())?;
            None
        }
        None => Some(current.as_ref().map_or("", |options| options.arguments.as_str())),
    };
    let text = serde_json::to_string(&ImporterRestore { fields, arguments })?;
    Options::recovery_parse(&text)?;
    Ok(text)
}

fn check_arguments(args: &Value, current: Option<&Options>) -> io::Result<()> {
    // 这里先比对两份参数的角色，不需要输出参数值来定位冲突。
    if args.as_str().is_none_or(credentials::sensitive_arguments) {
        return Err(invalid());
    }
    if current.is_some_and(|options| credentials::sensitive_arguments(&options.arguments)) {
        return Err(io::Error::other("现有 Bridge 参数含需保留的凭据，不能覆盖"));
    }
    Ok(())
}

fn validated_value(db: &Connection, row: Row<'_>, value: &Value) -> io::Result<Saved<'static>> {
    let text = match row.kind() {
        // 只恢复登记；稳定键不一致时不能用载荷指定另一个路径。
        Kind::Proton => return (value.as_str() == Some(row.key())).then_some(Saved::Registration).ok_or_else(invalid),
        Kind::Global => return value.as_bool().map(Saved::Enabled).ok_or_else(invalid),
        Kind::Profile => profile_text(row, db, value)?,
        Kind::Importer => importer_text(row, db, value)?,
    };
    Ok(Saved::Settings(text.into()))
}

pub(in crate::server::metadata) fn restore_db(db: &Connection, item: &Item) -> io::Result<()> {
    let kind = Kind::named(&item.kind).ok_or_else(invalid)?;
    let row = kind.row(&item.key)?;
    // 同时校验动作对应的业务键和独立载荷版本。
    let fields = payload(item)?;
    let deleted = fields.get("deleted").and_then(Value::as_bool) == Some(true);
    // 删除是独立后态，不接纳只用于合并或诊断的字段。
    if deleted {
        if fields.contains_key("needsConfiguration") || fields.contains_key("gameId") {
            return Err(invalid());
        }
        return row.delete_row(db);
    }
    let candidate = fields.get(kind.archive_field()).ok_or_else(invalid)?;
    let value = validated_value(db, row, candidate)?;
    row.write_current(db, value)?;
    // 回读比较公开投影，现场密钥保留时也不能掩盖其他字段的不一致。
    let readback = row.projected(db)?;
    if !super::super::scan::equivalent_for((&item.kind, &item.key), (readback.as_ref(), Some(&item.value))) {
        return Err(io::Error::other("个人数据回读不匹配；现有凭据未被覆盖"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn previous_profile_requires_bound_public_payload() -> io::Result<()> {
        let mut item = Item {
            kind: PROFILE.into(),
            key: "selected".into(),
            value: json!({"formatVersion":1,"gameId":"selected","profile":{"launch":{"args":"--quiet"}}}),
        };
        // 正例先锁定受支持载荷，反例逐一破坏归属、私密规则或字段约束。
        validate_previous_profile(&item)?;
        for value in [
            json!({"formatVersion":1,"profile":{"launch":{"args":"--quiet"}}}),
            json!({"formatVersion":1,"gameId":"another","profile":{"launch":{"args":"--quiet"}}}),
            json!({"formatVersion":1,"gameId":"selected","deleted":true}),
            json!({"formatVersion":1,"gameId":"selected","profile":{"launch":{"args":"--token=fixture"}}}),
            json!({"formatVersion":1,"gameId":"selected","profile":{"launch":{"preScript":"relative"}}}),
        ] {
            item.value = value;
            assert!(validate_previous_profile(&item).is_err());
        }
        Ok(())
    }
}
