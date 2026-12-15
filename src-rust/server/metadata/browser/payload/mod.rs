//! 所有入库值和外部 Chromium 回读共用校验，不能把展示时过滤的结果当作原件。
//! 载荷和不可读标签互斥；角色错误时必须停止当前观测，而非尽力接受。
//! 不可读的原因只以白名单角色表示，不能来自浏览器任意字符串。
mod bookmarks;
mod credentials;
mod draft;
pub(super) mod preferences;
pub(in crate::server) use preferences::validate_runtime_preferences;

pub(super) use credentials::has_auth_url;

use super::identity::Role;
use crate::server::metadata::invalid;
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
};

pub(super) const MAX_BYTES: u64 = 16 * 1024 * 1024;
const BAD_RECORD: &str = "Chromium 用户数据格式无法完整校验，原件未修改";
const NEEDS_URL: &str = "书签包含带凭据的地址；需重新配置，原件未修改";

const UNREADABLE: &str = "dataRecovery.reason.browserSourceUnreadable";
const BOOKMARK_CREDENTIALS: &str = "dataRecovery.reason.browserSourceBookmarkCredentials";

// 新观测使用稳定原因键，已保存的旧报告仍可按原语义重新核对。
pub(super) fn read_failure(reason: &str) -> Option<&'static str> {
    match reason {
        BAD_RECORD | UNREADABLE => Some(UNREADABLE),
        NEEDS_URL | BOOKMARK_CREDENTIALS => Some(BOOKMARK_CREDENTIALS),
        _ => None,
    }
}

/// 完整读数包含已校验值、无法读取的角色以及需要重配的凭据标签。
#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Records {
    pub records: BTreeMap<String, Value>,
    pub unreadable: BTreeSet<String>,
    pub credentials: BTreeSet<String>,
}

impl Records {
    // 凭据原因仅描述角色，不在报告或对象里带出 URL 本身。
    pub(super) fn reason(&self, role: &str) -> &'static str {
        if self.credentials.contains(role) { BOOKMARK_CREDENTIALS } else { UNREADABLE }
    }

    /// 不允许同一项既声明严格读成功，又单独标为不可读。
    pub(super) fn validate(&self) -> io::Result<()> {
        for (role, value) in &self.records {
            self.validate_record(role, value)?;
        }
        for role in &self.unreadable {
            validate_unreadable(role)?;
        }
        validate_credentials(self)
    }

    fn validate_record(&self, record: &str, value: &Value) -> io::Result<()> {
        let role = Role::from_name(record)?;
        if self.blocked(record) {
            return Err(bad_record());
        }
        validate_role(role, value)
    }

    /// 通配状态作用于整个来源或草稿域；它不会把各键解释为删除。
    pub(super) fn blocked(&self, role: &str) -> bool {
        blocked(&self.unreadable, role)
    }
}

// 通配值只允许表示整个来源或所有草稿，不能作为可写的业务键。
fn validate_unreadable(role: &str) -> io::Result<()> {
    if matches!(role, "*" | "draft:*") {
        return Ok(());
    }
    Role::from_name(role).map(drop)
}

// 这里只登记“需重配”的字段角色；凭据本身从不进入恢复库。
fn validate_credentials(records: &Records) -> io::Result<()> {
    if !records.credentials.is_subset(&records.unreadable) || records.credentials.iter().any(|role| role != "bookmarks") {
        return Err(bad_record());
    }
    Ok(())
}

pub(super) fn blocked(unreadable: &BTreeSet<String>, role: &str) -> bool {
    unreadable.contains("*") || unreadable.contains(role) || (role.starts_with("draft:") && unreadable.contains("draft:*"))
}

pub(super) fn bad_record() -> io::Error {
    invalid(BAD_RECORD)
}

/// 子进程和 CLI 输入都有上限；不回显 serde 的错误上下文，
/// 因为其中可能包含未通过校验的私密值。
pub(super) fn read_json<T: serde::de::DeserializeOwned>(input: impl Read) -> io::Result<T> {
    let mut bytes = Vec::new();
    input.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(bad_record());
    }
    serde_json::from_slice(&bytes).map_err(|_| bad_record())
}

fn object(value: &Value) -> io::Result<&Map<String, Value>> {
    value.as_object().ok_or_else(bad_record)
}

fn text(value: &Value) -> io::Result<&str> {
    value.as_str().ok_or_else(bad_record)
}

/// 业务对象携带自己的格式版本，不从字段缺省猜测旧版类型。
pub(super) fn validate(role: &str, value: &Value) -> io::Result<()> {
    validate_role(Role::from_name(role)?, value)
}

fn validate_role(role: Role<'_>, value: &Value) -> io::Result<()> {
    let fields = object(value)?;
    let version = fields.get("formatVersion").and_then(Value::as_u64);
    if version != Some(1) {
        return Err(bad_record());
    }
    match role {
        Role::Bookmarks => bookmarks::validate(value, fields),
        Role::ModPreferences => preferences::validate(value, fields.len()),
        Role::Preview | Role::Game(_) => draft::validate(value, fields),
    }
}
