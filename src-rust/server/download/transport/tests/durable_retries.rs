//! 用真实传输出口和有故障的保存回调验证持久请求授权；日志往返由恢复层测试。

use super::super::super::recovery::{RetryState, RetryUnit, UnitRetry};
use super::super::{
    TransferError,
    retry::{RetryKey, Unit},
};
use super::{
    Client, RetryBudget, TransferOptions, TransferRequest,
    fixture::{Bytes, Server},
};
use std::{
    fs, io,
    sync::{Arc, Mutex},
};

/// 测试使用同一个文件单元，重开不能把它识别成新的首发。
const STREAM: RetryKey = RetryKey { source: 0, unit: Unit::Stream };

/// 记录实际保存的最后快照。每次重开从这份数据构造新预算，模拟未发出暂停的进程结束。
fn opened(last: &Arc<Mutex<RetryState>>) -> RetryBudget {
    let old = last.lock().unwrap().clone();
    let durable = Arc::clone(last);
    RetryBudget::persisted(old, move |state| {
        *durable.lock().unwrap() = state.clone();
        Ok(())
    })
    .unwrap()
}

#[test]
fn registers_reissued_attempt_before_network_and_bounds_repeated_crashes() {
    // 每次重开只拥有上轮提交的状态，没有任何本进程的活跃句柄。
    let last = Arc::new(Mutex::new(RetryState::default()));
    for expected in 0..=3 {
        let budget = opened(&last);
        let outcome = budget.once(STREAM, &|| false, || {
            let record = last.lock().unwrap();
            assert_eq!(record.used, expected);
            assert_eq!(record.units[0].attempts, expected);
            assert!(record.units[0].issued);
            Ok(())
        });
        assert!(outcome.is_ok());
        // 测试不提交 EOF 或暂停；上轮未回执的派发应在下次实际重放才继续收费。
    }
    let budget = opened(&last);
    let stopped = budget.once::<()>(STREAM, &|| false, || panic!("耗尽单元额度不能出发"));
    assert!(matches!(stopped, Err(TransferError::Protocol(_))));
    assert_eq!(budget.used(), 3);
}

#[test]
fn observed_exhaustion_survives_a_crash_before_the_task_pause_receipt() {
    // 与上面的纯崩溃用例不同，最后一个单元已经实际报告了短读。
    let last = Arc::new(Mutex::new(RetryState { used: 12, ..RetryState::default() }));
    let error = opened(&last).once::<()>(STREAM, &|| false, || Err(TransferError::read_failure(io::ErrorKind::UnexpectedEof))).unwrap_err();
    assert!(error.recoverable());
    let reason = error.to_string();
    assert!(reason.contains("正文") && reason.contains("重试 0 次"));
    // 可恢复分类和禁止自动派发都要跨进程，而非重开时变成通用的额度失败。
    assert!(last.lock().unwrap().exhausted);
    let recovered = opened(&last);
    let error = recovered.once::<()>(STREAM, &|| false, || panic!("不应联网")).unwrap_err();
    assert_eq!(recovered.used(), 12);
    assert_eq!(error.to_string(), reason);
    assert!(error.recoverable());
}

#[test]
fn uncertain_dispatches_do_not_inflate_the_confirmed_retry_count() {
    let last = Arc::new(Mutex::new(RetryState::default()));
    // 三份授权在上一次进程中没有留下请求回执；额度收费不代表发生过三次超时。
    for _ in 0..3 {
        opened(&last).once(STREAM, &|| false, || Ok(())).unwrap();
    }
    let failure = opened(&last)
        .once::<()>(STREAM, &|| false, || Err(TransferError::request_once(ureq::Error::Timeout(ureq::Timeout::Connect), true)))
        .unwrap_err();
    assert!(failure.to_string().contains("连接超时（已确认重试 1 次）"));
    assert_eq!(last.lock().unwrap().used, 3);
}

#[test]
fn pausing_preserves_previous_process_evidence_and_already_charged_attempts() {
    // 进程失去一份已付费的请求，下次排空后的暂停应可区分这两类证据。
    let state = RetryState {
        used: 1,
        units: vec![UnitRetry { source: 0, unit: RetryUnit::Stream, attempts: 1, observed_retries: 0, issued: true, utc_ms: 0 }],
        ..RetryState::default()
    };
    let last = Arc::new(Mutex::new(state));
    let reopened = opened(&last);
    // 重启后尚未派出请求的暂停不能清除上一个进程的未回执标志。
    reopened.interrupt().unwrap();
    assert!(last.lock().unwrap().units[0].issued);
    assert!(matches!(reopened.once(STREAM, &|| false, || Err::<(), _>(TransferError::Stopped)), Err(TransferError::Stopped)));
    reopened.interrupt().unwrap();
    assert!(!last.lock().unwrap().units[0].issued);
    assert_eq!(reopened.used(), 2);

    // 已由本进程排空的重试保留原次数，下次不必为同一授权再次扣费。
    let resumed = opened(&last);
    resumed.once(STREAM, &|| false, || Ok(())).unwrap();
    assert_eq!(resumed.used(), 2);
    resumed.confirm_eof().unwrap();
    assert!(last.lock().unwrap().units.is_empty());
}

#[test]
fn never_sends_an_http_request_if_the_authorization_cannot_commit() {
    // 文件尝试开始时的保存回调失败，网络必须没有机会产生副作用。
    let server = Server::start("{}");
    let retry = RetryBudget::persisted(RetryState::default(), |_| Err(io::Error::other("授权事务失败"))).unwrap();
    let result = through_http(&[server.http("/file")], &retry);
    assert!(matches!(result, Err(TransferError::Write(_))));
    // 真正的服务端没有收到请求，不能只根据本地函数调用次数判断。
    assert!(!server.path("requests.jsonl").exists());
}

#[test]
fn does_not_send_to_the_next_mirror_before_selection_commits() {
    // 第一来源的授权正常落地，只有改变活动镜像的事务被拒绝。
    let server = Server::start(r#"{"/expired":[{"status":403}]}"#);
    let retry = RetryBudget::persisted(RetryState::default(), |state| {
        if state.active_source != 0 {
            return Err(io::Error::other("切换来源事务失败"));
        }
        Ok(())
    })
    .unwrap();
    let result = through_http(&[server.http("/expired"), server.http("/file")], &retry);
    assert!(matches!(result, Err(TransferError::Write(_))));
    // 已发出的旧源保留日志；备用源在提交失败后不应收到任何请求。
    let log = fs::read_to_string(server.path("requests.jsonl"));
    let log = log.unwrap();
    assert!(log.contains("/expired"));
    assert!(!log.contains("/file"));
}

/// 使用真实传输入口，保存失败必须先于套接字工作或迁移到下一来源。
fn through_http(sources: &[String], retry: &RetryBudget) -> Result<u64, TransferError> {
    let client = Client::new()?;
    let request = TransferRequest {
        sources,
        options: &TransferOptions::default(),
        retry,
        chunks: None,
        expected_length: None,
        source_range: None,
        observer: None,
        limiter: None,
    };
    client.transfer(request, &mut Bytes::default(), &|| false)
}
