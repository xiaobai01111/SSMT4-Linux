//! 只向窗口交付同一轮快照允许的行和汇总；旧宿主协议仍由原始枚举解析。

use super::{Host, PreviewRequest, Request, SettingsRequest, Source, Value};
use crate::server::cache_management::{
    State,
    preview::Preview,
    snapshot::{PAGE_SIZE, SOURCES, item_index},
};

#[cfg(test)]
mod tests;

// 诊断规则与原生请求一同解析，避免下载宿主另行维护缓存查询名称。
pub(crate) enum WindowAction {
    Read,
    Submit,
}

impl WindowAction {
    pub(crate) fn polling(self) -> bool {
        matches!(self, Self::Read)
    }

    // 不根据请求是否携带诊断号推断其权限。清理、扫描和批量选择都不是轮询。
    fn inventory(command: Request) -> Self {
        match command {
            Request::Scan {} | Request::CleanSafe { .. } => Self::Submit,
            Request::Status { .. } | Request::CleanStatus { .. } | Request::Summary { .. } | Request::Page { .. } => Self::Read,
        }
    }
}

// 与 Run::next_id 生成的进程号、纳秒时间和序号对应，实际归属仍由持有快照的宿主复核。
fn identifier(value: &Value) -> bool {
    let mut parts = value.as_str().unwrap_or_default().split('-');
    [8, 32, 16].into_iter().all(|limit| {
        let part = parts.next().unwrap_or_default();
        (1..=limit).contains(&part.len()) && crate::server::game_install::manifest::hex(part, part.len())
    }) && parts.next().is_none()
}

// 只有窗口协议经由 JS 数字传递页码。可选分类只能省略，不能用 null 或对象代替。
fn window_fields(request: &Value) -> bool {
    let mut ids = ["operationId", "scanId", "previewId"].into_iter().filter_map(|key| request.get(key));
    let offsets = [request.get("offset"), request["cursor"].get("offset")];
    let mut names = ["source", "mode"].into_iter().filter_map(|key| request.get(key));
    ids.all(identifier) && offsets.into_iter().flatten().all(|offset| number(offset).is_some()) && names.all(Value::is_string)
}

impl Host {
    // 正式反序列化器限制操作和字段，新增枚举成员必须明确它是读取还是主动操作。
    pub(crate) fn window_request(raw: &str, request: &Value) -> Option<WindowAction> {
        use WindowAction::{Read, Submit};
        if !window_fields(request) {
            return None;
        }
        if let Ok(command) = serde_json::from_str::<SettingsRequest>(raw) {
            return match command {
                SettingsRequest::Policy {} | SettingsRequest::AutoStatus {} => Some(Read),
                SettingsRequest::SavePolicy { .. } => request["policy"].is_object().then_some(Submit),
            };
        }
        if let Ok(command) = serde_json::from_str::<Request>(raw) {
            return Some(WindowAction::inventory(command));
        }
        Self::preview_request(raw, request)
    }

    fn preview_request(raw: &str, request: &Value) -> Option<WindowAction> {
        use WindowAction::{Read, Submit};
        // 游标只接受具名对象；空批次和无法映射到条目的编号不进入草稿。
        match serde_json::from_str::<PreviewRequest>(raw).ok()? {
            PreviewRequest::Members { cursor, .. } => (request["cursor"].is_object() && item_index(&cursor.id).is_ok()).then_some(Read),
            PreviewRequest::PreviewAdd { ids, .. } => {
                (Preview::valid_batch(&ids) && ids.iter().all(|id| item_index(id).is_ok())).then_some(Submit)
            }
            PreviewRequest::CleanPage { .. } => Some(Read),
            PreviewRequest::Preview { .. } | PreviewRequest::CleanConfirm { .. } => Some(Submit),
        }
    }

    // 执行号与扫描号拥有各自的生命周期，不能混用不同会话的进度。
    pub(crate) fn window_reply(request: &Value, value: &Value) -> bool {
        if request.get("operationId").is_some_and(|id| *id != value["operationId"]) {
            return false;
        }
        match request["op"].as_str().unwrap_or_default() {
            "cacheStatus" => {
                matches!(value["phase"].as_str(), Some("scanning" | "partial" | "complete" | "failed")) && aligned(value, "issueCodes")
            }
            "cacheSummary" => summary(value),
            "cachePage" | "cacheMembers" | "cacheCleanPage" => page(request, value),
            op => operation(op, request, value),
        }
    }
}

// 后台清理和人工选择都可能在扫描结束后才被窗口轮询。
fn operation(op: &str, request: &Value, value: &Value) -> bool {
    match op {
        "cacheCleanStatus" => cleanup(value),
        "cacheAutoStatus" => automatic(value),
        "cachePreview" | "cachePreviewAdd" => preview(value),
        "cachePolicy" | "cacheSavePolicy" => policy(request, value),
        _ => true,
    }
}

// 数字以 JS 能精确表达的范围传给窗口；空间字节量另走十进制字符串。
fn number(v: &Value) -> Option<u64> {
    v.as_u64().filter(|n| *n < 1u64 << 53)
}

fn source(v: &Value) -> Option<Source> {
    serde_json::from_value(v.clone()).ok()
}

fn state(v: &Value) -> bool {
    serde_json::from_value::<State>(v.clone()).is_ok()
}

fn summary(value: &Value) -> bool {
    let rows = number(&value["displayRows"]).zip(number(&value["items"]));
    if !rows.is_some_and(|(visible, count)| visible <= count && (visible != 0 || count == 0)) {
        return false;
    }
    let Some(sources) = value["sources"].as_array() else { return false };
    // 各分类必须一一对应，重复来源不能遮住另一个未报告的来源。
    let unique = sources.len() == SOURCES.len() && SOURCES.iter().all(|s| sources.iter().any(|v| v["source"] == s.name()));
    let reasons = value["capacity"]["reasons"].as_array();
    unique && reasons.is_some_and(|r| r.iter().all(|v| *v == "Partial" || state(v)))
}

fn page(request: &Value, value: &Value) -> bool {
    let Some(items) = value["items"].as_array() else { return false };
    let offset = request["offset"].as_u64().or_else(|| request["cursor"]["offset"].as_u64());
    if items.len() > PAGE_SIZE || !cursor(offset, items.len(), &value["next"]) {
        return false;
    }
    rows(request, items)
}

// 成员页不携带来源。其资格已由持有原始快照的宿主核验。
fn rows(request: &Value, items: &[Value]) -> bool {
    match request["op"].as_str() {
        Some("cachePage") => items.iter().all(|item| row(item, source(&request["source"]))),
        Some("cacheCleanPage") => items
            .iter()
            .all(|item| source(&item["source"]).is_some() && matches!(item["outcome"].as_str(), Some("deleted" | "skipped" | "failed"))),
        _ => true,
    }
}

fn row(item: &Value, scope: Option<Source>) -> bool {
    let actual = source(&item["source"]);
    // 未指明分类的入口沿用盘点快照的范围，不能读到日志。
    (item["source"].is_null() || actual.is_some())
        && Source::in_scope(actual, scope)
        && state(&item["state"])
        && number(&item["count"]).is_some_and(|n| n > 0)
}

// 只有完整页才可附加续页游标，下一页从绝对偏移开始计数。
fn cursor(offset: Option<u64>, size: usize, next: &Value) -> bool {
    next.is_null() || (size == PAGE_SIZE && number(next).is_some_and(|n| n.checked_sub(size as u64) == offset))
}

fn aligned(value: &Value, key: &str) -> bool {
    // 可选说明与原始问题逐项对应，不允许错位解释下一条失败。
    value.get(key).is_none_or(|items| items.as_array().zip(value["issues"].as_array()).is_some_and(|(a, b)| a.len() == b.len()))
}

fn cleanup(value: &Value) -> bool {
    let counts = number(&value["processed"]).zip(number(&value["total"]));
    matches!(value["phase"].as_str(), Some("cleaning" | "complete" | "failed"))
        && counts.is_some_and(|(done, total)| done <= total)
        && aligned(value, "issueDetails")
}

fn automatic(value: &Value) -> bool {
    let phase = value["phase"].as_str();
    // 执行号必须属于本轮自动清理，完成时一定有扫描号。
    let active = value["cleanId"].is_null() || value["cleanId"] == value["operationId"];
    let completed = phase != Some("complete") || !value["scanId"].is_null();
    let trigger = |v: &Value| *v == "startup" || source(v).is_some_and(|s| s != Source::Logs);
    matches!(phase, Some("idle" | "scanning" | "cleaning" | "complete" | "failed"))
        && active
        && completed
        && value["triggers"].as_array().is_some_and(|triggers| triggers.iter().all(trigger))
}

fn preview(value: &Value) -> bool {
    let Some(total) = number(&value["items"]) else { return false };
    ["projects", "files", "retainedItems"].iter().all(|key| number(&value[*key]).is_some_and(|n| n <= total))
}

fn policy(request: &Value, value: &Value) -> bool {
    // 待读取修复的草稿只能用于设置页，保存操作必须交付已保存的策略。
    let active = if value["active"].is_null() { value["activeIssue"].is_string() } else { value["activeIssue"].is_null() };
    let saved =
        !value["saved"].is_null() || (request["op"] == "cachePolicy" && value["savedIssue"].is_string() && value["defaults"].is_object());
    active && saved
}
