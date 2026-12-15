//! 版本化管理协议区分实时游标、历史文件、存储配置和输出屏障。

use super::{Logger, output, storage_policy::StoragePolicy};
use crate::server::config::storage::{PUBLISHED_UNSYNCED, READ_ONLY};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{
    io::{self, Write},
    time::Duration,
};

// 回执限额包含最后一个换行，调用方不必接收半条 JSON。
const REPLY_LIMIT: usize = 1024 * 1024;

// 稳定协议错误码不回显底层路径或配置输入。
#[derive(Debug, serde::Serialize, thiserror::Error)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Failure {
    #[error("诊断参数或数据无效")]
    Invalid,
    #[error("诊断会话或文件不存在")]
    NotFound,
    #[error("没有执行此诊断操作的权限")]
    Denied,
    #[error("诊断设备正忙或等待超时")]
    Busy,
    #[error("诊断存储没有足够空间")]
    NoSpace,
    #[error("诊断操作未完成")]
    Unavailable,
}

impl From<io::ErrorKind> for Failure {
    fn from(kind: io::ErrorKind) -> Self {
        use io::ErrorKind as K;
        match kind {
            K::InvalidData | K::InvalidInput => Self::Invalid,
            K::NotFound => Self::NotFound,
            K::PermissionDenied => Self::Denied,
            K::TimedOut | K::WouldBlock => Self::Busy,
            K::StorageFull | K::QuotaExceeded => Self::NoSpace,
            _ => Self::Unavailable,
        }
    }
}

// 对象的外层只允许协议字段；具体动作再校验自己的参数。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Command<'a> {
    v: u8,
    pub(super) action: String,
    // 外部批次必须独立解码事件；这里先借用原文，不让单个坏字段破坏封套。
    #[serde(borrow)]
    pub(super) args: &'a RawValue,
}

impl Command<'_> {
    pub(super) fn validate(&self) -> io::Result<()> {
        if self.v != 2 {
            return Err(invalid("诊断协议版本无效"));
        }
        let args = self.args.get();
        if !args.starts_with('{') {
            return Err(invalid("诊断协议参数无效"));
        }
        Ok(())
    }

    pub(super) fn checked_args(&self) -> io::Result<Value> {
        let args: Value = serde_json::from_str(self.args.get())?;
        // 禁止无参操作静默吞掉字段，避免调用方误以为筛选条件已经生效。
        let no_args = ["logFiles", "flush", "liveStart", "liveStop", "storagePolicy", "storagePolicyForm"].contains(&self.action.as_str());
        if no_args && args.as_object().is_some_and(|object| !object.is_empty()) {
            return Err(invalid("无参诊断操作不能携带其他字段"));
        }
        Ok(args)
    }
}

// 实时游标始终属于当前写者，不能附带会话号、过滤条件或磁盘路径。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LivePage {
    after: u64,
}

// 只接受文件的规范名称，不接受路径或自定义读取上限。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LogFile {
    name: String,
}

// 错误不得包含底层路径、搜索词或配置中的用户输入。
pub(super) fn reply(result: io::Result<Value>, writer: &mut impl Write) -> io::Result<()> {
    let response = match result {
        Ok(value) => json!({"ok":true,"value":value}),
        Err(error) => error_response(&error),
    };
    let bytes = serde_json::to_vec(&response)?;
    // 限制的是完整序列化正文；超限时只发送一个独立且可解析的应答帧。
    if bytes.len() >= REPLY_LIMIT {
        return writer.write_all(b"{\"ok\":false,\"error\":\"response too large\"}\n");
    }
    writer.write_all(&bytes)?;
    writer.write_all(b"\n")
}

fn error_response(error: &io::Error) -> Value {
    if let Some(issue) = crate::UiIssue::from_io(error) {
        // 两类已审查的错误可保留原提示，其他错误只交付稳定的业务原因键。
        if matches!(issue.code, PUBLISHED_UNSYNCED | READ_ONLY) {
            return json!({"ok":false,"code":issue.code,"error":error.to_string()});
        }
        if let Some(reason) = issue.volume_reason().or_else(|| crate::server::game_install::import_recovery::reason_key(error)) {
            return json!({"ok":false,"code":issue.code,"error":reason});
        }
    }
    // 未识别的 I/O 错误不应将底层路径带到控制平面。
    let kind = Failure::from(error.kind());
    json!({"ok":false,"code":kind,"error":kind.to_string()})
}

impl Logger {
    pub(super) fn control(&self, action: &str, args: Value) -> io::Result<Value> {
        match action {
            // ok 通常只表示入队；只有显式屏障才等待输出端完成。
            "flush" => self.flush(Duration::from_secs(2)).map(|()| Value::Null),
            "liveStart" => Ok(self.live_start().into()),
            // 关闭查看窗口不关闭写者；下一次打开建立新的接收边界。
            "liveStop" => {
                self.live_stop();
                Ok(Value::Null)
            }
            "livePage" => self.live_page(serde_json::from_value::<LivePage>(args)?.after),
            _ => storage_action(action, args),
        }
    }
}

// 写者继续使用启动时的磁盘策略；新游戏会话可读取刚保存的开关。
fn storage_action(action: &str, args: Value) -> io::Result<Value> {
    if action == "setStoragePolicy" {
        let policy: StoragePolicy = serde_json::from_value(args)?;
        return Ok(policy.save()?.control_value());
    }
    match action {
        // 普通读取保持旧回执，设置表单额外取得本次写者的限制。
        "storagePolicy" => Ok(StoragePolicy::load()?.control_value()),
        "storagePolicyForm" => Ok(StoragePolicy::load()?.form()),
        _ => history(action, args),
    }
}

// 查询历史只接受规范文件名，不借用写者的实时状态或存储设置。
fn history(action: &str, args: Value) -> io::Result<Value> {
    match action {
        "logFiles" => output::log_files().map(strings),
        "logFile" => {
            let args: LogFile = serde_json::from_value(args)?;
            output::log_file(&args.name).map(strings)
        }
        _ => Err(invalid("未知会话控制操作")),
    }
}

fn strings(values: Vec<String>) -> Value {
    Value::Array(values.into_iter().map(Value::String).collect())
}

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustix::fs::{Mode, OFlags, open};
    use std::fs::{self, File};

    #[test]
    fn policy_reply_preserves_published_but_unsynced_state() -> io::Result<()> {
        let temp = tempfile::tempdir()?;
        // O_PATH 可发布子项但不能同步目录；日志控制协议不能把此错误降成“未保存”。
        let dir = File::from(open(temp.path(), OFlags::PATH | OFlags::DIRECTORY, Mode::empty())?);
        let name = "log-storage.json";
        let text = r#"{"enabled":false}"#;
        let saved = crate::server::config::storage::replace((&dir, name.as_ref()), text);
        let mut wire = Vec::new();
        reply(saved.map(|()| Value::Null), &mut wire)?;
        let report: Value = serde_json::from_slice(&wire)?;
        assert_eq!(report["ok"], false);
        assert_eq!(report["code"], PUBLISHED_UNSYNCED);
        assert_eq!(fs::read_to_string(temp.path().join(name))?, text);
        Ok(())
    }
}
