//! Core 初始化顺序与失败处理。
//! 初始化期间可查询进度，后台任务要等到状态进入 Running 才能提交。

use super::{Core, CoreError, CoreResult, CoreState, ErrorCode, panic_message};
use std::panic::{AssertUnwindSafe, catch_unwind};

/// 先取得唯一的初始化权，再执行调用方提供的启动步骤。
/// 回调返回错误或发生可展开的 panic 时，都会进入 Failed 并保存原因。
pub(super) fn run(core: &Core, initialize: impl FnOnce() -> CoreResult<()>) -> CoreResult<()> {
    core.lock()?.state.transition(CoreState::Initializing)?;
    // 启动步骤在锁外执行，其他调用者此时可以查询状态。
    let result = match catch_unwind(AssertUnwindSafe(initialize)) {
        Ok(result) => result,
        Err(panic) => Err(CoreError::new(ErrorCode::Initialization, panic_message(panic))),
    };
    // 保存错误前补上操作名称，首次 start 和后续 stop 都能报告相同的失败位置。
    let result = result.map_err(|error| error.context("initialize core"));
    core.lock()?.finish(result, CoreState::Running)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::core::test_support::signal;
    use std::{error::Error, io, thread};

    /// 从回调内部读取状态，验证 Initializing 对调用者可见且读取时可以重新获得锁。
    #[test]
    fn starts_once_and_exposes_initialization_progress() -> CoreResult<()> {
        let core = Core::new();
        assert_eq!(core.state()?, CoreState::Created);
        core.start(|| {
            assert_eq!(core.state()?, CoreState::Initializing);
            Ok(())
        })?;
        assert_eq!(core.state()?, CoreState::Running);
        let duplicate = core.start(|| panic!("initializer ran twice")).unwrap_err();
        assert_eq!(duplicate.code(), ErrorCode::InvalidTransition);
        assert_eq!(core.state()?, CoreState::Running);
        core.stop()
    }

    /// 用真实的 I/O 错误检查调用链，确保附加操作名称后仍能取到底层错误类型。
    #[test]
    fn initialization_error_keeps_its_cause_and_leaves_core_failed() -> CoreResult<()> {
        let core = Core::new();
        let error = core.start(|| Err(CoreError::new(ErrorCode::Initialization, io::Error::other("startup output failed")))).unwrap_err();
        assert_eq!(error.code(), ErrorCode::Initialization);
        assert!(error.to_string().contains("initialize core"));
        assert!(error.source().and_then(Error::source).is_some_and(|cause| cause.is::<io::Error>()));
        assert_eq!(core.state()?, CoreState::Failed);
        assert_eq!(core.stop().unwrap_err().to_string(), error.to_string());
        assert_eq!(core.start(|| Ok(())).unwrap_err().code(), ErrorCode::InvalidTransition);
        assert!(core.spawn_task("after failure", |_| Ok(())).is_err());
        Ok(())
    }

    /// 捕获回调的 panic 后，Core 必须离开 Initializing 并保留诊断文本。
    #[test]
    fn initialization_panic_leaves_core_failed() -> CoreResult<()> {
        let core = Core::new();
        let error = core.start(|| panic!("setup panic")).unwrap_err();
        assert_eq!(error.code(), ErrorCode::Initialization);
        assert!(error.to_string().contains("setup panic"));
        assert_eq!(core.state()?, CoreState::Failed);
        Ok(())
    }

    /// 先等回调报告已进入，再尝试其他操作，使测试能稳定覆盖初始化窗口。
    #[test]
    fn concurrent_start_and_stop_cannot_interrupt_initialization() -> CoreResult<()> {
        let core = Core::new();
        let (entered, wait_for_entry) = signal("initializer entry");
        thread::scope(|scope| {
            let (resume, wait_for_resume) = signal("resume initializer");
            let initialize = move || {
                entered()?;
                wait_for_resume()
            };
            let initializing = scope.spawn(|| core.start(initialize));
            wait_for_entry()?;
            assert_eq!(core.start(|| panic!("duplicate")).unwrap_err().code(), ErrorCode::InvalidTransition);
            assert_eq!(core.stop().unwrap_err().code(), ErrorCode::InvalidTransition);
            assert!(matches!(core.spawn_task("early", |_| Ok(())), Err(error) if error.code() == ErrorCode::TaskRejected));
            assert_eq!(core.state()?, CoreState::Initializing);
            // 所有拒绝路径都检查完才放行，避免把初始化结束后的状态当作测试结果。
            resume()?;
            initializing.join().expect("initializer thread panicked")
        })?;
        core.stop()
    }
}
