//! 恢复值只含已验证的业务字段；旧游戏档案和凭据不进入配置快照。
//! 活动文档继续由 Config 管理；恢复候选只绑定业务键，不携带目标路径。

mod credentials;
mod files;
mod restore;
mod scan;

use super::Item;
use crate::server::config::{Scope, Settings, game};
use serde_json::{Value, json};
use std::io;

pub(in crate::server) use credentials::{credential_key, credential_url, private_field};
pub(in crate::server) use files::{file_witness, preserve, raw_file, try_read_lock};
pub(super) use restore::{preflight, restore};
pub(super) use scan::capture;
pub(in crate::server) use scan::legacy_profiles;

const GLOBAL: &str = "config-global";
const GAME: &str = "config-game";
pub(in crate::server) const LOG: &str = "log-storage";

pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, GLOBAL | GAME | LOG)
}

// 磁盘目录或当前默认值变化不会改变同一作用域的恢复身份。
fn identity(scope: Scope<'_>) -> (&'static str, &str) {
    match scope {
        Scope::Global => (GLOBAL, "global"),
        Scope::Game(id) => (GAME, id),
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Invalid configuration recovery item")
}

// 从索引读出的每个游戏键都重新验证，不能直接拼接到活动路径。
fn scope(item: &Item) -> io::Result<Scope<'_>> {
    match (item.kind.as_str(), item.key.as_str()) {
        (GLOBAL, "global") => Ok(Scope::Global),
        (GAME, id) => {
            game::check_id(id).map_err(|_| invalid())?;
            Ok(Scope::Game(id))
        }
        _ => Err(invalid()),
    }
}

// 旧 profile_json 由数据库写者迁移；还原普通游戏配置不能回放或覆盖它。
fn excluded(scope: Scope<'_>, key: &str) -> bool {
    matches!(scope, Scope::Game(_)) && key == "profile_json"
}

// 保留字段是否实际存在；凭据可报告字段名，但不写其值或替代值。
pub(in crate::server) fn value(scope: Scope<'_>, fields: &Settings) -> Value {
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
    json!({"formatVersion": 1, "scope": key, "fields": public, "needsConfiguration": roles})
}

// 配置写者持目录锁进入恢复库；源文件改名且回读成功后才由写者确认代次。
// 只改密钥不会产生可恢复的新值，不能借该操作确认另一次未授权的普通字段修改。
pub(in crate::server) fn prepare_save(scope: Scope<'_>, before: Option<&Settings>, after: &Settings) -> io::Result<Option<String>> {
    if !super::initialized()? {
        return Ok(None);
    }
    let (kind, key) = identity(scope);
    let before = before.map(|fields| value(scope, fields));
    let after = value(scope, after);
    if before.as_ref() == Some(&after) {
        return Ok(None);
    }
    super::prepare_change((kind, key), before.as_ref(), Some(&after))
}

#[cfg(test)]
mod tests;
