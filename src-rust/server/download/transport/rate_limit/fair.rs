//! 全局与任务额度由同一把锁保护。任务轮转，任务内按连接到达顺序发放。

use super::bucket::Bucket;
use std::{
    collections::{HashMap, VecDeque},
    thread::ThreadId,
    time::{Duration, Instant},
};

/// 同一线程同步等待时最多有一份申请；任务标识在该任务退出前不会重复。
#[derive(Clone, Copy)]
pub(super) struct Request {
    pub(super) task: usize,
    pub(super) worker: ThreadId,
}

/// 一个任务可同时有若干读就绪连接，它们共用本桶余额。
struct Queue {
    bucket: Bucket,
    waiting: VecDeque<ThreadId>,
}

/// ready 表只存至少有一个等待连接的活跃任务。
pub(super) struct Fair {
    global: Bucket,
    tasks: HashMap<usize, Queue>,
    ready: VecDeque<usize>,
}

impl Fair {
    pub(super) fn new(rate: u64, now: Instant) -> Self {
        Self { global: Bucket::new(rate, now), tasks: HashMap::new(), ready: VecDeque::new() }
    }

    /// 新任务有一次独立的局部突发，但不能重置已共享的全局额度。
    pub(super) fn add_task(&mut self, task: usize, rate: u64, now: Instant) {
        let queue = Queue { bucket: Bucket::new(rate, now), waiting: VecDeque::new() };
        self.tasks.insert(task, queue);
    }

    pub(super) fn enqueue(&mut self, request: Request) {
        let queue = self.queue(request.task);
        let first = queue.waiting.is_empty();
        queue.waiting.push_back(request.worker);
        // 同一任务始终只有一个轮转位置，新连接只增加其内部等待数量。
        if first {
            self.ready.push_back(request.task);
        }
    }

    /// 同一个许可同时消耗两桶额度。无额度的任务跳过本轮，不阻塞其他任务。
    pub(super) fn grant(&mut self, request: Request, maximum: usize, now: Instant) -> Option<usize> {
        let global = self.global.available(now);
        if global == 0 || self.eligible(now)? != request.task {
            return None;
        }
        let queue = self.queue(request.task);
        if queue.waiting.front().copied() != Some(request.worker) {
            return None;
        }
        let amount = global.min(queue.bucket.available(now)).min(maximum);
        queue.bucket.use_bytes(amount);
        self.global.use_bytes(amount);
        self.cycle(request.task);
        Some(amount)
    }

    /// 额外保留桶余额用于等待的线程不会阻塞已具备额度的其他任务。
    fn eligible(&mut self, now: Instant) -> Option<usize> {
        let tasks = &mut self.tasks;
        self.ready.iter().copied().find(|key| {
            let queue = tasks.get_mut(key).expect("有等候连接的任务仍已登记");
            queue.bucket.available(now) != 0
        })
    }

    fn cycle(&mut self, task: usize) {
        let queue = self.queue(task);
        queue.waiting.pop_front();
        let more = !queue.waiting.is_empty();
        // 当前任务跳到队尾。同一任务的其他连接不能一直抢在已经等待的任务之前。
        self.ready.retain(|&key| key != task);
        if more {
            self.ready.push_back(task);
        }
    }

    /// 等待队列中取消的连接必须清除；已经花费的令牌无需补发给其他任务。
    pub(super) fn cancel(&mut self, request: Request) {
        let queue = self.queue(request.task);
        queue.waiting.retain(|&worker| worker != request.worker);
        if queue.waiting.is_empty() {
            self.ready.retain(|&task| task != request.task);
        }
    }

    /// TaskLimiter 借用结束后撤销该任务的流水线槽。
    pub(super) fn remove_task(&mut self, task: usize) {
        let leaving = self.tasks.remove(&task);
        debug_assert!(leaving.is_some_and(|queue| queue.waiting.is_empty()));
    }

    /// 下次可能发放的时间取全局和最快的活动任务中较晚的一方。
    pub(super) fn delay(&mut self, now: Instant) -> Duration {
        let tasks = &mut self.tasks;
        let local = self
            .ready
            .iter()
            .map(|task| {
                let queue = tasks.get_mut(task).expect("有等候连接的任务仍已登记");
                queue.bucket.delay(now)
            })
            .min()
            .unwrap_or_default();
        self.global.delay(now).max(local)
    }

    fn queue(&mut self, task: usize) -> &mut Queue {
        let queue = self.tasks.get_mut(&task);
        queue.expect("限速连接的任务仍已登记")
    }
}
