//! 启动门禁只等重启前已经越过发布屏障的父任务。发布者仍由原游戏工人驱动。

use super::{Record, Service, Slot, State, deploy::CacheDeployment, invalid, task_cache, task_record};
use std::{
    io,
    path::Path,
    sync::{Arc, TryLockError},
};

#[derive(Default)]
pub(super) struct Publications {
    // 只在服务恢复活动槽时记录，之后的新安装不会加入这个集合。
    parents: Vec<Recovery>,
}

struct Recovery {
    parent: Arc<Record>,
    // 部署损坏先留诊断。原工人仍能以真实失败历史结清同一任务。
    issue: Option<String>,
}

impl Publications {
    pub(super) fn capture(&mut self, root: &Path, slot: &Slot) {
        let observed = pending(root, slot);
        if matches!(observed, Ok(false)) {
            return;
        }
        self.parents.push(Recovery { parent: Arc::clone(&slot.record), issue: observed.err().map(|error| error.to_string()) });
    }

    fn verify(&self, root: &Path, state: &State) -> io::Result<bool> {
        // 检查所有原记录，避免一件尚在发布时隐藏另一件失去凭据的情况。
        let mut ready = true;
        for expected in &self.parents {
            ready &= restored(root, expected, state).map_err(|error| problem(expected.parent.id, error))?;
        }
        Ok(ready)
    }
}

impl Service {
    pub(crate) fn cache_recovery_ready(&self) -> io::Result<bool> {
        // 工人在同一锁下交换终态和历史，核对不能用两个不同时间点的读数判断就绪。
        let state = match self.state.try_lock() {
            Ok(state) => state,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(_)) => return Err(io::Error::other("游戏任务状态锁异常")),
        };
        state.require_open()?;
        self.startup.verify(&self.root, &state)
    }
}

fn pending(root: &Path, slot: &Slot) -> io::Result<bool> {
    // 已同步成功历史的父任务在恢复活动表时已结清，不会进入这里。
    let record = &slot.record;
    match record.phase.as_str() {
        "publishing" => Ok(true),
        "verifying" | "extracting" => {
            // 普通解包仍属活动任务，只有已签发布回执会进入启动依赖。
            let deploy = CacheDeployment::load((root, &slot.dir), (record.id, record.sha()?))?;
            Ok(deploy.is_some_and(|deploy| deploy.direct_publication_pending()))
        }
        _ => Ok(false),
    }
}

fn restored(root: &Path, expected: &Recovery, state: &State) -> io::Result<bool> {
    let old = &expected.parent;
    let (_, directory) = task_cache::open_task(root, old.id)?;
    let db = state.receipts.read_connection().map_err(io::Error::other)?;
    let current: Record = task_record::load_from(db, old.id, &directory)?.ok_or_else(invalid)?;
    current.validate(old.id)?;
    // 原目录和冻结计划一起校验，即使替代目录复用同一任务号也不能释放启动门禁。
    if current.directory != old.directory || current.game_id != old.game_id || current.plan_sha256 != old.plan_sha256 {
        return Err(invalid());
    }
    let active = state.active.get(&old.id);
    // 持久化失败会在原槽中保留诊断，门禁自行重试时不消耗这份提示。
    if let Some(slot) = active {
        return match slot.problem.as_ref().or(expected.issue.as_ref()) {
            Some(reason) => Err(io::Error::other(reason.clone())),
            None => Ok(false),
        };
    }
    // 只有原工人退出活动表并留下匹配历史才算结算。即使是失败终态也须已持久化。
    if current.settled && current.matches_history(db)? {
        return Ok(true);
    }
    Err(io::Error::other("旧游戏发布缺少已持久化的终态凭据"))
}

fn problem(id: i64, error: io::Error) -> io::Error {
    io::Error::new(error.kind(), format!("游戏安装 {id} 发布恢复：{error}"))
}
