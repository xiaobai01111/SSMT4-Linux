//! 用真实子进程的退出状态和管道验证解析失败，不依赖外部 DNS 或玩家的任务记录。

use super::{Deadline, Lookup, NextTimeout};
use crate::server::download::{
    DownloadError,
    transport::{
        RetryBudget, TransferError, deadline,
        retry::{RetryKey, TASK_RETRIES, Unit},
    },
};
use std::{
    process::{Command, Stdio},
    time::Duration,
};
use ureq::{Error, Timeout};

fn output(script: &str, limit: Duration) -> Result<String, Error> {
    let child = Command::new("sh").args(["-c", script]).stdout(Stdio::piped()).spawn().unwrap();
    // 与下载请求共用截止时间；子进程未退出时，测试也必须能够结束。
    deadline::during(limit, &|| false, || {
        Lookup(child).output(Deadline::new(NextTimeout { after: limit.into(), reason: Timeout::Resolve })?)
    })
}

fn attempt(script: &str, used: u8) -> DownloadError {
    let key = RetryKey { source: 0, unit: Unit::Stream };
    let outcome = RetryBudget::new(used)
        .once(key, &|| false, || output(script, Duration::from_secs(2)).map_err(|error| TransferError::request_once(error, true)));
    outcome.unwrap_err().into()
}

#[test]
fn unexpected_exit_or_signal_backs_off_then_pauses_when_spent() {
    // 先检查还有配额的调度结果，再从已耗尽的总预算检查父任务得到的暂停原因。
    for (script, reason) in [("exit 42", "exit status: 42"), ("kill -TERM $$", "signal: 15"), ("exit 2", "未返回地址")] {
        assert!(matches!(attempt(script, 0), DownloadError::Backoff { reason: text, .. } if text.contains(reason)));
        assert!(
            matches!(attempt(script, TASK_RETRIES), DownloadError::NetworkPaused(text) if text.contains(reason) && text.contains("已确认重试 0 次"))
        );
    }
}

#[test]
fn getent_usage_failures_do_not_consume_retries() {
    // 参数或数据库不受支持时，换一轮预算也无法修复系统助手。
    for (script, reason) in [("exit 1", "exit status: 1"), ("exit 3", "exit status: 3")] {
        assert!(matches!(attempt(script, 0), DownloadError::Transport(text) if text.contains(reason)));
    }
}

#[test]
fn oversized_output_is_not_a_timeout_or_a_process_failure() {
    let output_at_limit = output("exec head -c 8192 /dev/zero", Duration::from_secs(2)).unwrap();
    assert_eq!(output_at_limit.as_bytes(), &[0; 8192]);
    // 第二个输出足以塞满管道，使先等退出再读取的实现误报超时。
    for script in ["exec head -c 8193 /dev/zero", "exec yes"] {
        assert!(matches!(attempt(script, 0), DownloadError::Transport(text) if text.contains("输出超过 8192 字节")));
    }
}

#[test]
fn stalled_helper_still_obeys_the_dns_deadline() {
    // 保持写端打开但不输出，不能让管道读取绕过 DNS 时限。
    assert!(matches!(output("exec sleep 5", Duration::from_millis(20)), Err(Error::Timeout(Timeout::Resolve))));
}
