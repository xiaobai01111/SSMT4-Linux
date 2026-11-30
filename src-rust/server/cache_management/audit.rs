//! 使用业务日志的统一出口。记录归属、任务和卷，原下载地址、用户名及任意文件名都不参与拼接。
use super::{Inventory, Source, snapshot::Snapshot};
use crate::logging::{Event, Level};
use std::{collections::BTreeSet, io, path::Path, time::Instant};

pub(super) fn event(id: &str, (level, name): (Level, &str), message: &str) -> Event {
    // 使用真实缓存批次号，可从页面回执定位整个操作经过的阶段。
    let mut entry = Event::new(level, ("cache_management", name), message);
    entry.operation_id = Some(id.into());
    entry
}

// 业务层的诊断供本机结果面板原样读取。写日志时改用固定短语，避免泄露卷外文件路径。
pub(super) fn reason(raw: &str) -> Option<String> {
    // 系统错误由稳定错误码解释，业务拒绝则只保留可辨识的原因类别。
    let kinds = [
        ("挂载", "挂载点已变化"),
        ("替换", "原文件已被替换"),
        ("身份", "对象身份未通过复核"),
        ("锁", "业务锁不可用"),
        ("恢复", "仍有恢复依赖或恢复凭据异常"),
        ("引用", "文件仍可能被引用"),
        ("凭据", "业务凭据无法复核"),
        ("保留", "业务判定需要保留"),
        ("不存在", "原文件已不存在"),
    ];
    kinds.iter().find(|(word, _)| raw.contains(word)).map(|(_, safe)| (*safe).into())
}

pub(super) fn scopes(id: &str, root: &Path, found: &Inventory) {
    // 外盘只记录传输日志确实定位到的范围。设备、挂载与任务号足以同业务记录交叉核对。
    let mut external = BTreeSet::new();
    for item in &found.entries {
        // 硬链接或重复来源登记不应使同一登记范围反复刷日志。
        if item.claim.owner.source != Source::Logs && !item.path.starts_with(root) {
            external.insert((item.claim.owner.task, item.stamp.device, item.stamp.mount));
        }
    }
    for (task, device, mount) in external {
        let text = format!("已登记的外部下载暂存，设备={device} 挂载={mount}");
        let mut entry = event(id, (Level::Info, "scan_external"), &text);
        entry.task_id = task.map(|id| id.to_string());
        entry.record();
    }
}

pub(super) fn scanned(id: &str, started: Instant, result: &io::Result<Snapshot>) {
    let end = match result {
        Ok(snapshot) => {
            // 摘要仅包含受控来源代码和数值，任务显示名与本地文件名在明细中单独交付。
            let summary = snapshot.summary(None);
            let msg = format!(
                "缓存条目={} 缓存分配字节={} 各分类占用={} 遗漏范围={}",
                summary["items"],
                snapshot.allocated(),
                summary["sources"],
                snapshot.issues.len()
            );
            event(id, (Level::Info, "scan_finished"), &msg)
        }
        Err(error) => problem(id, ("scan_failed", "CACHE_SCAN"), error),
    };
    // 每个结束事件都包含单调时钟耗时，包括因离线或权限失败的扫描。
    end.elapsed_since(started).record();
}

pub(super) fn problem(id: &str, (name, code): (&str, &str), error: &io::Error) -> Event {
    let text = format!("操作未完成，系统错误类别={:?}", error.kind());
    // 保留 errno 使 ENOSPC、只读卷和文件已移走可在现场区分。
    Event {
        code: Some(error.raw_os_error().map_or_else(|| code.to_owned(), |n| format!("{code}_{n}"))),
        cause: reason(&error.to_string()),
        ..event(id, (Level::Error, name), &text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_keep_correlation_without_user_paths_or_urls() {
        let private = io::Error::other("文件身份已变化 /private-volume/name https://example.invalid/auth?token=do-not-log");
        // 直接检查传给日志出口的字段，连初次发送给 Electron 的帧也不会含原始 URL。
        let diagnostic = problem("a-ff-3", ("scan_failed", "CACHE_SCAN"), &private);
        assert_eq!(diagnostic.code.as_deref(), Some("CACHE_SCAN"));
        let frame = serde_json::json!(diagnostic);
        assert_eq!(frame["operationId"], "a-ff-3");
        assert_eq!(frame["cause"], "对象身份未通过复核");
        let output = frame.to_string();
        assert!(!output.contains("private-volume") && !output.contains("example.invalid") && !output.contains("do-not-log"));
    }
}
