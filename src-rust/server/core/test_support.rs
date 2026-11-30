//! Core 并发测试的运行态准备与线程同步。

use super::{Core, CoreError, CoreResult, ErrorCode};
use std::{error::Error, sync::mpsc, time::Duration};

/// 任务调度和关闭用例从 Running 开始，初始化失败直接返回给测试。
pub(super) fn running_core() -> CoreResult<Core> {
    let core = Core::new();
    core.start(|| Ok(()))?;
    Ok(core)
}

/// 通道消息决定测试步骤的顺序，时限用来发现始终没有到达的同步点。
pub(super) const TIMEOUT: Duration = Duration::from_secs(5);

/// 收发双方使用同一个步骤名，断开或超时的底层错误指明失败发生在哪一端。
fn at_step<T, E: Error + Send + Sync + 'static>(step: &str, result: Result<T, E>) -> CoreResult<T> {
    result.map_err(|error| CoreError::new(ErrorCode::Synchronization, error).context(step))
}

/// 建立一个具名的测试通道。多个任务可各持一个发送端，等待方共用固定的超时上限。
pub(super) fn channel<T: Send + Sync + 'static>(step: &'static str) -> (impl Fn(T) -> CoreResult<()> + Clone, impl Fn() -> CoreResult<T>) {
    let (sender, receiver) = mpsc::channel();
    let deliver = move |value| at_step(step, sender.send(value));
    let receive = move || at_step(step, receiver.recv_timeout(TIMEOUT));
    (deliver, receive)
}

/// 只需确认步骤已到达时，双方直接通知和等待，无需传递数据。
pub(super) fn signal(step: &'static str) -> (impl Fn() -> CoreResult<()> + Clone, impl Fn() -> CoreResult<()>) {
    let (notify, wait) = channel(step);
    (move || notify(()), wait)
}

/// 分别断开两端，验证失败既能定位到步骤，也保留标准库报告的具体原因。
#[test]
fn disconnected_endpoints_keep_the_step_and_cause() {
    fn assert_failure<E: Error + 'static>(result: CoreResult<()>, step: &str) {
        let error = result.expect_err("disconnected channel succeeded");
        assert_eq!(error.code(), ErrorCode::Synchronization);
        assert!(error.to_string().contains(step));
        assert!(error.source().and_then(Error::source).is_some_and(|cause| cause.is::<E>()));
    }

    let (notify, wait) = signal("worker entry");
    drop(wait);
    assert_failure::<mpsc::SendError<()>>(notify(), "worker entry");

    let (notify, wait) = signal("worker release");
    drop(notify);
    assert_failure::<mpsc::RecvTimeoutError>(wait(), "worker release");
}
