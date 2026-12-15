//! 在持有当前记录的进程中核对原始值，只修改本次选择的字段或书签。
use super::super::payload::{bad_record, preferences::defaults};
use super::{MODS, Record};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io;
use url::Url;

// 已保存的设置不受随后资源默认值变更影响。
pub(super) fn preferences(record: &Record) -> io::Result<Value> {
    match &record.document {
        Some(value) => Ok(value["preferences"].clone()),
        None => defaults(),
    }
}

pub(super) fn view(role: &str, record: &Record) -> io::Result<Value> {
    if role == MODS {
        return preferences(record);
    }
    Ok(record.document.as_ref().map_or_else(|| json!([]), |v| v["links"].clone()))
}

// 预期的表单冲突以稳定原因码返回，格式错误和读写失败沿错误通道传播。
type Outcome = io::Result<Option<&'static str>>;

pub(super) fn apply(record: &mut Record, role: &str, edit: Value) -> Outcome {
    if role == MODS {
        return patch_preferences(record, edit);
    }
    edit_bookmarks(record, serde_json::from_value(edit).map_err(|_| bad_record())?)
}

// 重置影响所有字段，普通编辑只允许一项。基线已变化时不能用旧表单覆盖当前设置。
fn patch_preferences(record: &mut Record, edit: Value) -> Outcome {
    let fields = edit.as_object().filter(|fields| fields.len() == 2).ok_or_else(bad_record)?;
    // 默认值读取异常时应终止编辑，不建立部分写入的记录。
    let mut current = preferences(record)?;
    if fields.get("expected") != Some(&current) {
        return Ok(Some("changed"));
    }
    if edit["reset"] == true {
        current = defaults()?;
    } else {
        let patch = edit["patch"].as_object().filter(|p| p.len() == 1).ok_or_else(bad_record)?;
        for (key, value) in patch {
            *current.get_mut(key).ok_or_else(bad_record)? = value.clone();
        }
    }
    record.document = Some(json!({"formatVersion":1,"preferences":current}));
    Ok(None)
}

// 新增没有 previous，删除没有 next。修改和删除必须给出完整的原行。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Change {
    previous: Option<Value>,
    next: Option<Link>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Link {
    name: String,
    url: String,
}

// 仅接收网页地址，与现有书签的严格校验共用凭据规则。
fn address(input: &str) -> Option<String> {
    let scheme = input.split_once("://")?.0.to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https") || input.contains('\\') || input.chars().any(|c| c.is_ascii_control()) {
        return None;
    }
    let parsed = Url::parse(input).ok()?;
    if super::super::payload::has_auth_url(parsed.as_str()) {
        return None;
    }
    parsed.has_host().then(|| parsed.to_string())
}

fn edit_bookmarks(record: &mut Record, change: Change) -> Outcome {
    let document = record.document.get_or_insert_with(|| json!({"formatVersion":1,"links":[]}));
    let links = document["links"].as_array_mut().ok_or_else(bad_record)?;
    // 不能仅按 ID 找到后直接覆盖。另一窗口可能已经改过同一条记录的名称。
    let selected = change.previous.as_ref().and_then(|previous| links.iter().position(|link| link == previous));
    if change.previous.is_some() && selected.is_none() {
        return Ok(Some("changed"));
    }
    let Some(next) = change.next else {
        let _removed = links.remove(selected.ok_or_else(bad_record)?);
        return Ok(None);
    };
    upsert(links, &mut record.last_id, (selected, next))
}

// URL 唯一性按规范地址比较，编辑同一行时允许只改标题。
fn upsert(links: &mut Vec<Value>, last_id: &mut u64, (selected, next): (Option<usize>, Link)) -> Outcome {
    if next.name.trim().is_empty() {
        return Ok(Some("name"));
    }
    let Some(url) = address(next.url.trim()) else { return Ok(Some("url")) };
    if links.iter().enumerate().any(|(i, v)| Some(i) != selected && v["url"] == url) {
        return Ok(Some("duplicate"));
    }
    let entry = |id| json!({"id":id,"name":next.name.trim(),"url":url});
    if let Some(index) = selected {
        links[index] = entry(links[index]["id"].as_u64().ok_or_else(bad_record)?);
    } else {
        // 删除最大 ID 后仍然单调递增，避免旧窗口误操作新书签。
        *last_id = last_id.checked_add(1).ok_or_else(bad_record)?;
        links.push(entry(*last_id));
    }
    Ok(None)
}
