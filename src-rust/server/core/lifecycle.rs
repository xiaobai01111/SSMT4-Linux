//! Core 生命周期与退出清理。
//! 关闭权由一次 Running → Stopping 转换取得。任务全部结束后才能公布最终状态。

use super::{Core, CoreError, CoreResult, CoreState, ErrorCode, Tasks};

/// 正常关闭后可以再次调用。初始化或关闭失败时，后续调用会取回此前保存的错误。
pub(super) fn stop(core: &Core) -> CoreResult<()> {
    let tasks = {
        let mut inner = core.lock()?;
        if inner.state == CoreState::Stopped {
            return Ok(());
        }
        if let Some(error) = &inner.failure {
            return Err(error.clone());
        }
        // 在改变状态前拒绝任务内部的关闭请求，使外部线程仍能完整执行关闭。
        if inner.tasks.contains_current_thread() {
            return Err(CoreError::new(ErrorCode::Lifecycle, "a background task cannot stop its own core"));
        }
        // 状态和任务登记表共用一把锁，发出取消时，所有此前获准的任务都已在表内。
        inner.state.transition(CoreState::Stopping)?;
        inner.tasks.cancel_all()
    };
    // join 期间任务仍能查询 Core 状态，新的提交会看到 Stopping。
    let result = Tasks::wait_all(&tasks).map_err(|error| error.context("stop core"));
    let mut inner = core.lock()?;
    // 所有句柄均已等待，失败信息由 finish 保存，登记表可以释放。
    inner.tasks = Tasks::default();
    inner.finish(result, CoreState::Stopped)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::server::core::{
        TaskHandle,
        test_support::{TIMEOUT, running_core, signal},
    };
    use std::{sync::Arc, thread, time::Instant};

    /// 区分首次启动前的无效关闭，以及正常退出后允许的重复关闭。
    #[test]
    fn stops_idempotently_and_rejects_restart() -> CoreResult<()> {
        let core = Core::new();
        assert_eq!(core.stop().unwrap_err().code(), ErrorCode::InvalidTransition);
        core.start(|| Ok(()))?;
        core.stop()?;
        core.stop()?;
        assert_eq!(core.state()?, CoreState::Stopped);
        assert_eq!(core.start(|| Ok(())).unwrap_err().code(), ErrorCode::InvalidTransition);
        assert!(matches!(core.spawn_task("late", |_| Ok(())), Err(error) if error.code() == ErrorCode::TaskRejected));
        Ok(())
    }

    /// 任务确认取消后会停在通道上，由测试线程决定何时允许它真正退出。
    /// 因此测试可以稳定观察“收到取消”和“完成关闭”之间的状态。
    fn spawn_gated_worker(
        core: &Arc<Core>,
        name: &'static str,
        acknowledge: impl FnOnce() -> CoreResult<()> + Send + 'static,
    ) -> CoreResult<(Arc<TaskHandle>, impl FnOnce() -> CoreResult<()>)> {
        let observed = Arc::clone(core);
        let (release, wait_for_release) = signal("release cancelled task");
        let handle = core.spawn_task(name, move |token| {
            let deadline = Instant::now() + TIMEOUT;
            while !token.is_cancelled() {
                assert!(Instant::now() < deadline, "cancellation did not reach {name}");
                thread::yield_now();
            }
            assert_eq!(observed.state()?, CoreState::Stopping);
            acknowledge()?;
            wait_for_release()
        })?;
        Ok((handle, release))
    }

    /// 用两个分开放行的任务检验关闭期间的提交、重复关闭和外部等待。
    #[test]
    fn shutdown_cancels_every_task_rejects_submissions_and_waits() -> CoreResult<()> {
        let core = Arc::new(running_core()?);
        let (cancelled, wait_for_cancellation) = signal("task cancellation acknowledgement");
        let (first, release_first) = spawn_gated_worker(&core, "first", cancelled.clone())?;
        let (_, release_second) = spawn_gated_worker(&core, "second", cancelled)?;
        let releases = [release_first, release_second];
        thread::scope(|scope| -> CoreResult<()> {
            let stopping = scope.spawn(|| core.stop());
            // 两个任务都确认取消后才放行，逐个取消并等待的实现会在此超时。
            for _ in &releases {
                wait_for_cancellation()?;
            }
            assert_eq!(core.running_tasks()?, releases.len());
            assert!(
                matches!(core.spawn_task("too late", |_| panic!("rejected task ran")), Err(error) if error.code() == ErrorCode::TaskRejected)
            );
            assert_eq!(core.stop().unwrap_err().code(), ErrorCode::InvalidTransition);
            assert!(!stopping.is_finished());
            // 同一任务既有独立等待者，也在关闭线程的等待列表里。
            let waiting = scope.spawn(|| first.wait());
            for release in releases {
                release()?;
            }
            stopping.join().expect("shutdown thread panicked")?;
            waiting.join().expect("task waiter thread panicked")
        })?;
        assert_eq!(core.state()?, CoreState::Stopped);
        assert_eq!(core.running_tasks()?, 0);
        core.stop()
    }

    /// 自身关闭请求必须在任务线程中发起，才能验证拒绝后 Core 仍处于 Running。
    #[test]
    fn worker_cannot_join_itself_by_stopping_the_core() -> CoreResult<()> {
        let core = Arc::new(running_core()?);
        let from_worker = Arc::clone(&core);
        core.spawn_task("self-stop", move |_| {
            assert_eq!(from_worker.stop().unwrap_err().code(), ErrorCode::Lifecycle);
            Ok(())
        })?
        .wait()?;
        assert_eq!(core.state()?, CoreState::Running);
        core.stop()
    }

    /// 屏障让提交与关闭从同一点竞争。先取得锁的一方决定本次提交能否执行。
    #[test]
    fn a_submission_racing_shutdown_is_either_joined_or_rejected() -> CoreResult<()> {
        use std::sync::{
            Barrier,
            atomic::{AtomicBool, Ordering},
        };

        let core = running_core()?;
        let start = Barrier::new(2);
        let executed = Arc::new(AtomicBool::new(false));
        let worker_flag = Arc::clone(&executed);
        let work = move |_| {
            worker_flag.store(true, Ordering::Release);
            Ok(())
        };
        let (submission, ran_at_shutdown) = thread::scope(|scope| -> CoreResult<_> {
            let submitting = scope.spawn(|| {
                start.wait();
                core.spawn_task("racing submission", work)
            });
            start.wait();
            core.stop()?;
            // 在等待提交线程之前取样，才能发现 stop 返回后才执行的任务。
            let ran_at_shutdown = executed.load(Ordering::Acquire);
            let submission = submitting.join().expect("submission thread panicked");
            Ok((submission, ran_at_shutdown))
        })?;
        assert_eq!(submission.is_ok(), ran_at_shutdown);
        match submission {
            Ok(task) => task.wait(),
            Err(error) => {
                assert_eq!(error.code(), ErrorCode::TaskRejected);
                Ok(())
            }
        }
    }
}
