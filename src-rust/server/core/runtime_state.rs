//! Core 运行状态及其合法转换。

use super::{CoreError, CoreResult, ErrorCode};

/// 每个 Core 只经历一次启动。Stopped 与 Failed 都是终态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CoreState {
    Created,
    /// 启动回调正在执行，其他线程可以查询进度。
    Initializing,
    /// 初始化已完成，可以登记后台任务。
    Running,
    /// 关闭线程已取得关闭权，当前登记的任务正在取消或等待回收。
    Stopping,
    Stopped,
    Failed,
}

impl CoreState {
    /// 只有表中列出的转换才会更新状态，非法请求把原状态留给下一次查询。
    pub(super) fn transition(&mut self, next: Self) -> CoreResult<()> {
        use CoreState::*;
        match (*self, next) {
            (Created, Initializing) | (Initializing, Running | Failed) | (Running, Stopping) | (Stopping, Stopped | Failed) => {
                *self = next;
                Ok(())
            }
            (current, _) => Err(CoreError::new(ErrorCode::InvalidTransition, format!("cannot transition from {current:?} to {next:?}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{CoreState, ErrorCode};

    fn assert_transition(from: CoreState, to: CoreState, allowed: bool) {
        let expected = if allowed { (Ok(()), to) } else { (Err(ErrorCode::InvalidTransition), from) };
        let mut state = from;
        let result = state.transition(to).map_err(|error| error.code());
        assert_eq!((result, state), expected, "{from:?} -> {to:?}");
    }

    #[test]
    fn validates_every_state_transition() {
        use CoreState::*;
        // 每个状态既作起点又作终点，空的后继列表也参与检查，覆盖终态的所有拒绝路径。
        let successors: &[(CoreState, &[CoreState])] = &[
            (Created, &[Initializing]),
            (Initializing, &[Running, Failed]),
            (Running, &[Stopping]),
            (Stopping, &[Stopped, Failed]),
            (Stopped, &[]),
            (Failed, &[]),
        ];
        for &(from, allowed) in successors {
            for &(to, _) in successors {
                assert_transition(from, to, allowed.contains(&to));
            }
        }
    }
}
