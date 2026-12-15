//! 缓存协议沿用宿主的有界帧。枚举限制可接受的字段，本地路径只由业务模块决定。

use super::{Host, Source, policy::Policy};
mod window;
use serde::Deserialize;
use serde_json::Value;
use std::io;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all_fields = "camelCase", deny_unknown_fields)]
// 操作号只接受本宿主创建的批次，偏移由上一页的回执给出。
enum Request {
    #[serde(rename = "cacheScan")]
    Scan {},
    #[serde(rename = "cacheCleanSafe")]
    CleanSafe { scan_id: String, source: Option<Source> },
    #[serde(rename = "cacheCleanStatus")]
    CleanStatus { operation_id: String },
    #[serde(rename = "cacheStatus")]
    Status { operation_id: String },
    // 摘要和分页绑定同一轮扫描。
    #[serde(rename = "cacheSummary")]
    Summary { scan_id: String, source: Option<Source> },
    #[serde(rename = "cachePage")]
    Page { scan_id: String, offset: usize, source: Option<Source> },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// id 绑定原始快照中的代表条目；offset 仅在该行的成员中计数。
struct MemberCursor {
    id: String,
    offset: usize,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all_fields = "camelCase", deny_unknown_fields)]
// 每一段分页选择只携带数字条目，确认时只带最新预览号。
enum PreviewRequest {
    #[serde(rename = "cacheMembers")]
    Members { scan_id: String, cursor: MemberCursor },
    #[serde(rename = "cachePreview")]
    Preview { scan_id: String, mode: super::preview::Mode, source: Option<Source> },
    #[serde(rename = "cachePreviewAdd")]
    PreviewAdd { preview_id: String, ids: Vec<String> },
    // 返回的执行号沿用安全清理进度查询。
    // 历史结果只接受本次宿主创建的操作号。
    #[serde(rename = "cacheCleanPage")]
    CleanPage { operation_id: String, offset: usize },
    #[serde(rename = "cacheCleanConfirm")]
    CleanConfirm { preview_id: String, confirmed: bool },
}

impl PreviewRequest {
    // 确认只识别最新一次后端签发的选择集，正文路径始终来自快照。
    fn apply(self, host: &Host) -> io::Result<Value> {
        match self {
            Self::Members { scan_id, cursor } => host.members(&scan_id, &cursor.id, cursor.offset),
            Self::Preview { scan_id, mode, source } => host.preview(&scan_id, (mode, source)),
            Self::PreviewAdd { preview_id, ids } => host.extend_preview(&preview_id, ids),
            Self::CleanPage { operation_id, offset } => host.clean_page(&operation_id, offset),
            Self::CleanConfirm { preview_id, confirmed } => host.confirm(&preview_id, confirmed),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", deny_unknown_fields)]
// 显式固定线上操作名，使 Rust 枚举改名不会改变 preload 协议。
enum SettingsRequest {
    #[serde(rename = "cachePolicy")]
    Policy {},
    #[serde(rename = "cacheAutoStatus")]
    AutoStatus {},
    #[serde(rename = "cacheSavePolicy")]
    SavePolicy { policy: Policy },
}

// 改配置只影响下次启动，保存回执同时显示本次已加载的值。
impl SettingsRequest {
    fn apply(self, host: &Host) -> io::Result<Value> {
        match self {
            Self::AutoStatus {} => host.auto_status(),
            Self::Policy {} => Ok(host.settings(Policy::from_fields(&Policy::document()?))),
            Self::SavePolicy { policy } => Ok(host.settings(Ok(policy.save()?))),
        }
    }
}

impl Host {
    // 非缓存操作继续由原有宿主协议处理，保留原请求的参数校验和错误细节。
    pub(crate) fn dispatch_if_supported(&self, line: &[u8]) -> Option<io::Result<Value>> {
        if let Ok(request) = serde_json::from_slice::<Request>(line) {
            return Some(self.reply(request));
        }
        // 成员页与预览使用同一轮扫描，字段不允许跨操作混用。
        if let Ok(request) = serde_json::from_slice::<PreviewRequest>(line) {
            return Some(request.apply(self));
        }
        // 设置请求写入经过全局配置锁，独立于扫描工作线程的生命周期。
        serde_json::from_slice::<SettingsRequest>(line).ok().map(|r| r.apply(self))
    }

    fn reply(&self, request: Request) -> io::Result<Value> {
        match request {
            Request::Scan {} => self.start(),
            Request::CleanSafe { scan_id, source } => self.clean_safe(&scan_id, source),
            Request::CleanStatus { operation_id } => self.clean_status(&operation_id),
            Request::Status { operation_id } => self.status(&operation_id),
            Request::Summary { scan_id, source } => self.summary(&scan_id, source),
            Request::Page { scan_id, offset, source } => self.page(&scan_id, offset, source),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_start_shares_id_until_host_stops() -> io::Result<()> {
        let host = Host::with_policy(Ok(Policy::default()));
        let start = || host.dispatch_if_supported(br#"{"op":"cacheScan"}"#).expect("支持缓存扫描");
        let first = start()?;
        assert_eq!(first, start()?);
        let id = first["operationId"].as_str().ok_or_else(|| io::Error::other("缺少操作号"))?;
        assert_eq!(host.status(id)?["phase"], "scanning");
        // 扫描发布之前，同一扫描号只能查询进度，不能读取叶或成员。
        assert!(host.page(id, 0, None).is_err());
        assert!(host.members(id, "0", 0).is_err());
        host.stop();
        assert!(start().is_err());
        Ok(())
    }

    #[test]
    fn foreign_ids_cannot_read_results() -> io::Result<()> {
        let host = Host::with_policy(Ok(Policy::default()));
        host.start()?;
        // 即使在同一个应用内，也不能用上一个宿主保存的编号获取新批次。
        let expired = host.status("other-session").unwrap_err();
        assert_eq!(expired.to_string(), "缓存操作已过期，请重新扫描");
        assert_eq!(crate::UiIssue::from_io(&expired).unwrap().code, "CACHE_SCAN_EXPIRED");
        // 按操作类型保留错误码，前端才能选择重新扫描还是放弃过期的清理进度。
        let expired_cleanup = host.clean_status("other-session").unwrap_err();
        assert_eq!(crate::UiIssue::from_io(&expired_cleanup).unwrap().code, "CACHE_CLEANUP_EXPIRED");
        Ok(())
    }

    #[test]
    fn rejects_an_arbitrary_client_path() {
        let host = Host::with_policy(Ok(Policy::default()));
        // 外层不接受路径；成员游标也不能绕开同一个校验边界。
        let forged: [&[u8]; 3] = [
            br#"{"op":"cacheScan","path":"/client-supplied"}"#,
            br#"{"op":"cacheMembers","scanId":"scan","cursor":{"id":"0","offset":0,"path":"/client-supplied"}}"#,
            // 重复的 `op` 不能以末项覆盖首项来选择另一条操作路径。
            br#"{"op":"cacheScan","op":"cachePolicy"}"#,
        ];
        for request in forged {
            assert!(host.dispatch_if_supported(request).is_none());
        }
    }
}
