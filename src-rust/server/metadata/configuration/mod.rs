//! 恢复值只含已验证的业务字段；旧游戏档案和凭据不进入配置快照。
//! 活动文档继续由 Config 管理；恢复候选只绑定业务键，不携带目标路径。

mod credentials;
mod files;
pub(super) mod full_backup;
mod observation;
mod publication;
mod restore;
mod scan;

use super::{Item, plan::ReadOnly};
use crate::server::config::{Config, Scope, Settings, game, home_games};
use serde_json::{Value, json};
use std::io;

pub(in crate::server) use credentials::{credential_key, credential_url, private_field};
pub(in crate::server) use files::{file_witness, raw_file, try_read_lock};
pub(super) use observation::corrupted_witness;
pub(super) use publication::Ticket;
pub(super) use restore::{portable_source, preflight, preflight_write, previous_witness, restore, resume};
pub(super) use scan::capture;
pub(in crate::server) use scan::legacy_profiles;

pub(super) const HOME: &str = "config-home-games";
pub(super) const HOME_KEY: &str = "global";
// 旧全局与日志键仍可识别迁移来源，但不是现行配置恢复目标。
pub(super) const LEGACY_GLOBAL: &str = "config-global";
pub(super) const GAME: &str = "config-game";
pub(super) const LEGACY_LOG: &str = "log-storage";
// 缺失见证只授权仍空缺的目标；历史还原还要另外固定父目录。
pub(super) const ABSENT: &str = "cfg1:absent";

pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, HOME | GAME)
}

fn read_only(item: &Item) -> ReadOnly {
    if item.kind == HOME { ReadOnly::Config } else { ReadOnly::GameConfig }
}

// 磁盘目录或当前默认值变化不会改变同一作用域的恢复身份。
fn identity(scope: Scope<'_>) -> (&'static str, &str) {
    match scope {
        Scope::Global => (HOME, HOME_KEY),
        Scope::Game(id) => (GAME, id),
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid configuration recovery item")
}

// 从索引读出的每个游戏键都重新验证，不能直接拼接到活动路径。
fn scope(item: &Item) -> io::Result<Scope<'_>> {
    match (item.kind.as_str(), item.key.as_str()) {
        (HOME, HOME_KEY) => Ok(Scope::Global),
        (GAME, id) => {
            game::check_id(id).map_err(|_| invalid())?;
            Ok(Scope::Game(id))
        }
        _ => Err(invalid()),
    }
}

// 历史候选除了写入字段以外，还要校验会显示在报告里的归档字段名。
pub(super) fn validate_previous(item: &Item) -> io::Result<()> {
    let scope = scope(item)?;
    let envelope = item.value.as_object().ok_or_else(invalid)?;
    let roles = envelope.get("needsConfiguration");
    let fields = item.value["fields"].as_object().ok_or_else(invalid)?;
    if envelope.len() != 3 + usize::from(roles.is_some())
        || item.value["formatVersion"].as_u64() != Some(1)
        || item.value["scope"].as_str() != Some(item.key.as_str())
    {
        return Err(invalid());
    }
    // 全局投影只携带首页关系，不允许旁带游戏凭据角色。
    let Some(roles) = roles else { return Ok(()) };
    if scope == Scope::Global {
        return Err(invalid());
    }
    let mut omitted = Settings::new();
    for role in roles.as_array().ok_or_else(invalid)? {
        let role = role.as_str().ok_or_else(invalid)?;
        if excluded(scope, role) || fields.contains_key(role) || omitted.insert(role.into(), String::new()).is_some() {
            return Err(invalid());
        }
    }
    Config::validate(scope, &omitted).map_err(|_| invalid())
}

// 旧 profile_json 由数据库写者迁移；还原普通游戏配置不能回放或覆盖它。
fn excluded(scope: Scope<'_>, key: &str) -> bool {
    matches!(scope, Scope::Game(_)) && key == "profile_json"
}

// 保留字段是否实际存在；凭据可报告字段名，但不写其值或替代值。
pub(in crate::server) fn value(scope: Scope<'_>, fields: &Settings) -> Option<Value> {
    if scope == Scope::Global {
        let fields = home_games::recovery_fields(fields)?;
        return Some(json!({"formatVersion": 1, "scope": HOME_KEY, "fields": fields}));
    }
    let mut public = serde_json::Map::new();
    let mut roles = Vec::new();
    for (key, value) in fields.iter().filter(|(key, _)| !excluded(scope, key)) {
        if private_field(key, value) {
            roles.push(key);
        } else {
            public.insert(key.clone(), json!(value));
        }
    }
    let (_, key) = identity(scope);
    Some(json!({"formatVersion": 1, "scope": key, "fields": public, "needsConfiguration": roles}))
}

// 旧全局对象只为迁入游戏关联读取一次，其余字段不再进入任何新对象。
pub(super) fn from_legacy_global(mut value: Value) -> Option<Value> {
    if value["formatVersion"] != 1 || value["scope"] != HOME_KEY {
        return None;
    }
    let fields = value.get_mut("fields")?.as_object_mut()?;
    fields.retain(|key, _| home_games::is_field(key));
    let fields = serde_json::from_value(Value::Object(std::mem::take(fields))).ok()?;
    self::value(Scope::Global, &fields)
}

// 配置写者持目录锁进入恢复库；源文件改名且回读成功后才由写者确认代次。
// 只改密钥不会产生可恢复的新值，不能借该操作确认另一次未授权的普通字段修改。
pub(in crate::server) fn prepare_save(scope: Scope<'_>, before: Option<&Settings>, after: &Settings) -> io::Result<Option<String>> {
    if scope == Scope::Global && !home_games::recovery_changed(before, after) {
        return Ok(None);
    }
    let (kind, key) = identity(scope);
    let before = before.and_then(|fields| value(scope, fields));
    let after = value(scope, after);
    if before == after {
        return Ok(None);
    }
    super::prepare_change((kind, key), before.as_ref(), after.as_ref())
}

#[cfg(test)]
mod tests;
