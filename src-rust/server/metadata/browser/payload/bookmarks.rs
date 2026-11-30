//! 浏览器事务依赖正序、安全且稳定的书签 ID，以及原样的唯一 URL。
//! 不重排或删除非法项，整组失败时保持现有浏览器数据。
use super::{bad_record, credentials::has_auth_url};
use serde::Deserialize;
use serde_json::{Map, Value};
use std::{collections::BTreeSet, io};
use url::Url;

// 书签 ID 必须能在 Chromium 的 JSON 与 IndexedDB 数值间无损往返。
const MAX_ID: u64 = 9_007_199_254_740_991;

// 借用原记录中的字符串，避免验证时复制私人标题或 URL。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link<'a> {
    id: u64,
    name: &'a str,
    url: &'a str,
}

/// 可选提示仅允许 urls 角色；任意其他载荷字段都不是当前书签协议。
pub(super) fn validate(value: &Value, fields: &Map<String, Value>) -> io::Result<()> {
    let credential_flag = fields.get("needsConfiguration");
    if credential_flag.is_some_and(invalid_configuration)
        || fields.keys().any(|key| !matches!(key.as_str(), "formatVersion" | "links" | "needsConfiguration"))
    {
        return Err(bad_record());
    }
    let links = value["links"].as_array().ok_or_else(bad_record)?;
    let mut urls = BTreeSet::new();
    let mut previous = 0;
    for raw in links {
        let link = Link::deserialize(raw).map_err(|_| bad_record())?;
        validate_link(&link, previous)?;
        if !urls.insert(link.url) {
            return Err(bad_record());
        }
        previous = link.id;
    }
    Ok(())
}

fn invalid_configuration(roles: &Value) -> bool {
    let roles = roles.as_array().map(Vec::as_slice);
    !matches!(roles, Some([role]) if role.as_str() == Some("urls"))
}

// 不重新规范化 URL：索引与实际事务都用浏览器已有的规范拼写。
fn validate_link(link: &Link<'_>, previous: u64) -> io::Result<()> {
    let parsed = Url::parse(link.url).map_err(|_| bad_record())?;
    if link.id <= previous
        || link.id > MAX_ID
        || link.name.trim().is_empty()
        || !matches!(parsed.scheme(), "http" | "https")
        || !parsed.has_host()
        || parsed.as_str() != link.url
        || has_auth_url(link.url)
    {
        return Err(bad_record());
    }
    Ok(())
}
