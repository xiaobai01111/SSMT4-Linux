//! 快照序号随执行结果保留，界面重扫后依旧能分页查看本次真正处理过的条目。
use super::{Source, snapshot::Item};
use crate::{
    UiIssue,
    logging::{Event, Level},
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Outcome {
    Deleted,
    Skipped,
    Failed,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Row {
    #[serde(flatten)]
    detail: ItemDetail,
    source: Source,
    // 无独立下载中心任务号的资源归属使用空值。
    task_id: Option<String>,
    outcome: Outcome,
}

// 短回执和明细页复用同一字段定义；业务原因不进入统一日志。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ItemDetail {
    id: String,
    code: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason_code: Option<&'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    reason_params: BTreeMap<String, String>,
}

impl Row {
    pub(super) fn observed(index: usize, item: &Item, result: io::Result<bool>) -> io::Result<Self> {
        // 入队选项必须有归属。多份相互冲突的凭据也有实际来源，按其归组报告跳过。
        let (source, task) = item.group();
        let source = source.ok_or_else(|| io::Error::other("清理清单缺少业务来源"))?;
        Ok(Self::classified(index, (source, task), result))
    }

    fn classified(index: usize, (source, task): (Source, Option<i64>), result: io::Result<bool>) -> Self {
        // ID 始终来自原快照，不随回执完成顺序或分页偏移变化。
        let (outcome, detail) = ItemDetail::classify(index.to_string(), result);
        Self { detail, source, task_id: task.map(|id| id.to_string()), outcome }
    }
}

impl ItemDetail {
    fn classify(id: String, result: io::Result<bool>) -> (Outcome, Self) {
        let (outcome, code, reason) = match result {
            Ok(true) => (Outcome::Deleted, "CACHE_DELETED", "已删除"),
            Ok(false) => (Outcome::Skipped, "CACHE_ABSENT", "原文件已不存在"),
            Err(error) => return Self::from_error(id, error),
        };
        (outcome, Self { id, code: code.into(), reason: reason.into(), reason_code: None, reason_params: BTreeMap::new() })
    }

    fn from_error(id: String, error: io::Error) -> (Outcome, Self) {
        let (outcome, code) = rejection(&error);
        // 先取原始诊断，再消费错误并移出本地化参数，无需复制参数表。
        let reason = error.to_string();
        // 只有缓存原因键参与本地化；其他业务错误也保留原始诊断。
        let (reason_code, reason_params) = error
            .into_inner()
            .and_then(|inner| inner.downcast::<UiIssue>().ok())
            .filter(|issue| issue.code.starts_with("cache.reason."))
            .map(|issue| (Some(issue.code), issue.params))
            .unwrap_or_default();
        (outcome, Self { id, code, reason, reason_code, reason_params })
    }
}

// 类别锁忙和归属不符分别报告。实际文件操作保留系统 errno 以区分只读卷、权限或空间错误。
fn rejection(error: &io::Error) -> (Outcome, String) {
    if error.kind() == io::ErrorKind::WouldBlock {
        return (Outcome::Skipped, "CACHE_BUSY".into());
    }
    match error.raw_os_error() {
        Some(number) => (Outcome::Failed, format!("CACHE_OS_{number}")),
        None => (Outcome::Skipped, "CACHE_RECHECK".into()),
    }
}

enum Issue {
    // 引用结果的存储位置，而不是可能不连续的快照编号。
    Item(usize),
    Batch(String),
}

impl Issue {
    fn reply(&self, rows: &[Row]) -> (Value, Value) {
        match self {
            Self::Item(index) => {
                let detail = &rows[*index].detail;
                (Value::String(format!("条目 {}：{}", detail.id, detail.reason)), json!(detail))
            }
            Self::Batch(reason) => (Value::String(reason.clone()), Value::Null),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Progress {
    pub operation_id: String,
    // 请求键用于受理后断线重试，不向前端输出重复数据。
    #[serde(skip)]
    request_key: String,
    // 清理完成与后续重扫分别由各自的操作编号报告。
    pub phase: &'static str,
    // 总数是确认时的候选数量，不代表容量轮次会逐项尝试。
    pub total: usize,
    pub processed: usize,
    #[serde(skip)]
    // 明细独立分页，不随状态轮询重复发送。
    rows: Vec<Row>,
    deleted: usize,
    skipped: usize,
    failed: usize,
    // 保留首个磁盘失败；批次本身无法继续时覆盖为中止原因。
    #[serde(skip)]
    failure: Option<String>,
    // 列表有界，逐项问题引用既有结果，不在内存中再复制一份。
    #[serde(skip)]
    issues: Vec<Issue>,
    issue_count: usize,
    // 重扫号在最后一个叶子给出结果后生成。
    pub rescan_id: Option<String>,
}

impl Progress {
    pub fn new(id: String, request_key: String, total: usize) -> Self {
        Self {
            operation_id: id,
            request_key,
            phase: "cleaning",
            total,
            processed: 0,
            rows: Vec::new(),
            deleted: 0,
            skipped: 0,
            failed: 0,
            failure: None,
            issues: Vec::new(),
            issue_count: 0,
            rescan_id: None,
        }
    }

    // 操作号由宿主产生，重复请求只允许重新获取原来的号。
    pub fn repeated(&self, key: &str) -> Option<serde_json::Value> {
        (self.request_key == key).then(|| serde_json::json!({"operationId":self.operation_id}))
    }
    pub fn record(&mut self, row: Row) {
        // 每个已尝试的叶子只占一条结果。达到容量目标后未尝试者不进入回执。
        let count = match row.outcome {
            Outcome::Deleted => &mut self.deleted,
            Outcome::Skipped => &mut self.skipped,
            Outcome::Failed => {
                self.failure.get_or_insert_with(|| row.detail.reason.clone());
                &mut self.failed
            }
        };
        *count += 1;
        // 少量问题内嵌到轮询回执，完整失败详情保存在明细页。
        if row.outcome != Outcome::Deleted {
            self.issue_count += 1;
            if self.issues.len() < 32 {
                self.issues.push(Issue::Item(self.rows.len()));
            }
        }
        self.rows.push(row);
        self.processed = self.rows.len();
    }

    pub(super) fn status(&self) -> io::Result<Value> {
        let mut result = serde_json::to_value(self)?;
        // 原文与结构化明细按数组位置对应；整批失败有原文而没有条目明细。
        let mut issues = Vec::with_capacity(self.issues.len());
        let mut details = Vec::with_capacity(self.issues.len());
        for issue in &self.issues {
            let (summary, detail) = issue.reply(&self.rows);
            issues.push(summary);
            details.push(detail);
        }
        result["issues"] = issues.into();
        result["issueDetails"] = details.into();
        Ok(result)
    }

    pub fn page(&self, offset: usize) -> io::Result<Value> {
        // 正好读到尾部可返回空页；已发布的回执仍拒绝越界游标。
        if offset > self.rows.len() {
            return Err(io::Error::other("清理结果页游标无效"));
        }
        let tail = &self.rows[offset..];
        // 清理期间已完成的前缀不会移动。最终回执发布后可按同一游标重新读取。
        let rows = &tail[..tail.len().min(50)];
        let end = offset + rows.len();
        Ok(json!({"operationId":self.operation_id,"items":rows,"next":(end < self.rows.len()).then_some(end)}))
    }

    // 一项真正的删除失败也要出现在后台轮次中，重扫成功不应抹去失败。
    pub fn failure(&self) -> Option<String> {
        self.failure.clone()
    }

    pub fn abort(&mut self, reason: String) {
        self.phase = "failed";
        self.failure = Some(reason.clone());
        // 行级问题还有完整分页；整批失败必须出现在短回执，即使前 32 条早已被占满。
        self.issue_count += 1;
        self.issues.insert(0, Issue::Batch(reason));
        self.issues.truncate(32);
    }

    pub(super) fn terminal_event(&self) -> Event {
        // 部分磁盘失败也不能报成功；安全跳过只保留在回执，不改变日志等级。
        let event = |tag, message| super::audit::event(&self.operation_id, tag, message);
        if self.failure.is_some() {
            return event((Level::Error, "clean_failed"), "删除失败");
        }
        // 容量清理达到目标后允许剩余候选不执行。
        if self.processed < self.total {
            return event((Level::Info, "clean_stopped"), "停止删除：已达到容量目标");
        }
        let message = if self.deleted == 0 { "删除完成：未删除文件" } else { "成功删除" };
        event((Level::Info, "clean_finished"), message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // 用相同的业务归属构造实际分类后的回执，不为测试单独定义结果码。
    fn attempt(index: usize, result: io::Result<bool>) -> Row {
        Row::classified(index, (Source::GameInstall, Some(7)), result)
    }

    #[test]
    fn every_attempt_survives_short_status_and_paged_results() -> io::Result<()> {
        let mut progress = Progress::new("9-f-1".into(), "scan".into(), 60);
        // 多于 32 条问题才会截断短回执；逐项结果必须保留全部稳定页。
        for index in 0..60 {
            progress.record(attempt(index, Ok(false)));
        }
        assert_eq!((progress.processed, progress.skipped, progress.issues.len()), (60, 60, 32));
        // 查询状态或翻页都不消费结果；旧位置可重复读取。
        let first = progress.page(0)?;
        assert_eq!(first["next"], 50);
        let last = progress.page(50)?;
        assert_eq!(last["items"][9]["id"], "59");
        assert!(last["next"].is_null());
        assert_eq!(progress.page(60)?["items"], json!([]));
        assert!(progress.page(61).is_err());
        progress.phase = "complete";
        // 仅跳过文件时，批次完成但不能声称已删除。
        assert_eq!(progress.terminal_event().message, "删除完成：未删除文件");
        progress.abort("存储卷已离线".into());
        let status = progress.status()?;
        assert_eq!(status["issues"][0], "存储卷已离线");
        assert!(status["issueDetails"][0].is_null());
        assert_eq!(status["issueDetails"][1], json!({"id":"0","code":"CACHE_ABSENT","reason":"原文件已不存在"}),);
        assert_eq!((progress.issue_count, progress.issues.len()), (61, 32));
        assert_eq!(progress.terminal_event().event, "clean_failed");
        Ok(())
    }

    #[test]
    fn terminal_log_reports_capacity_stop_and_partial_failure() {
        let mut progress = Progress::new("9-f-1".into(), "scan".into(), 3);
        progress.phase = "complete";
        // 达到容量目标后有未尝试的候选；结束状态须保留原批次号。
        progress.record(attempt(0, Ok(true)));
        let stopped = progress.terminal_event();
        assert_eq!(stopped.event, "clean_stopped");
        assert_eq!(stopped.operation_id.as_deref(), Some("9-f-1"));
        let read_only = io::Error::from_raw_os_error(rustix::io::Errno::ROFS.raw_os_error());
        progress.record(attempt(2, Err(read_only)));
        // 已有成功也不能掩盖磁盘失败；逐项原因和身份不进入日志。
        let failed = progress.terminal_event();
        assert_eq!(failed.event, "clean_failed");
        assert_eq!(failed.level, Level::Error);
        assert_eq!(failed.message, "删除失败");
    }

    #[test]
    fn missing_busy_and_disk_failure_have_distinct_receipts() {
        // 同一项目重试时的 ENOENT 不代表又成功释放一份空间。
        let io_failure = std::io::Error::from_raw_os_error(rustix::io::Errno::NOSPC.raw_os_error());
        let samples = [
            (Ok(false), Outcome::Skipped, "CACHE_ABSENT"),
            (Err(io::ErrorKind::WouldBlock.into()), Outcome::Skipped, "CACHE_BUSY"),
            (Err(io_failure), Outcome::Failed, "CACHE_OS_28"),
        ];
        for (sample, expected, code) in samples {
            let row = attempt(0, sample);
            assert!(row.outcome == expected);
            assert_eq!(row.detail.code, code);
        }
    }

    #[test]
    fn item_issue_metadata_keeps_its_raw_reason_in_both_replies() -> io::Result<()> {
        let mut progress = Progress::new("9-f-1".into(), "scan".into(), 1);
        let raw = "业务复核要求保留：opaque";
        let issue = UiIssue::new("cache.reason.keptAfterVerification", raw).param("reason", "opaque".into());
        progress.record(attempt(4, Err(io::Error::other(issue))));
        let status = progress.status()?;
        let page = progress.page(0)?;
        // 分页仍以扁平条目携带来源和任务号，短回执不重复这些状态字段。
        assert_eq!(page["items"][0]["source"], "game_install");
        assert_eq!(page["items"][0]["taskId"], "7");
        assert!(!status["issueDetails"][0].as_object().unwrap().contains_key("source"));
        assert_eq!(status["issues"][0], format!("条目 4：{raw}"));
        for detail in [&status["issueDetails"][0], &page["items"][0]] {
            assert_eq!(detail["id"], "4");
            assert_eq!(detail["reason"], raw);
            assert_eq!(detail["reasonCode"], "cache.reason.keptAfterVerification");
            assert_eq!(detail["reasonParams"]["reason"], "opaque");
        }
        Ok(())
    }
}
