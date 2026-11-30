//! 使用可推进的单调时刻分别检查突发、低速定点余数及任务轮转。

use super::{
    bucket::Bucket,
    fair::{Fair, Request},
};
use std::{
    thread,
    time::{Duration, Instant},
};

#[test]
fn retains_fractional_credit_and_never_accumulates_unbounded_burst() {
    // 用虚拟时刻消费初始突发并模拟长期暂停。
    let start = Instant::now();
    let mut bucket = Bucket::new(1, start);
    assert_eq!(bucket.available(start), 1);
    bucket.use_bytes(1);
    // 1 B/s 需要两段亚秒补充共同得到完整一字节，分次读取不能丢余数。
    assert_eq!(bucket.available(start + Duration::from_millis(500)), 0);
    assert_eq!(bucket.available(start + Duration::from_secs(1)), 1);
    assert_eq!(bucket.available(start + Duration::from_secs(3600)), 1);
}

#[test]
fn shares_both_buckets_without_starving_ready_peers() {
    let now = Instant::now();
    let mut state = Fair::new(8, now);
    state.add_task(1, 1, now);
    state.add_task(2, 0, now);
    let (first, second, third) = requests();
    state.enqueue(first);
    state.enqueue(second);
    state.enqueue(third);
    // A 仅有一字节本地额度，B 可消费另一全局字节。之后同一时刻两者都无全局配额。
    assert_eq!(state.grant(first, 8192, now), Some(1));
    assert_eq!(state.grant(third, 8192, now), Some(1));
    assert_eq!(state.grant(second, 8192, now), None);
    let half = now + Duration::from_millis(500);
    state.enqueue(third);
    // A 尚无令牌，B 不会等 A；它只能用全局桶此时恢复到的两字节。
    assert_eq!(state.grant(third, 8192, half), Some(2));
    assert_eq!(state.grant(second, 8192, now + Duration::from_secs(1)), Some(1));
}

#[test]
fn alternates_between_eligible_tasks_and_releases_cancelled_turns() {
    // 不限速时直接验证队列顺序和撤回，不受令牌不足干扰。
    let now = Instant::now();
    let mut state = Fair::new(0, now);
    state.add_task(1, 0, now);
    state.add_task(2, 0, now);
    let (first, second, third) = requests();
    state.enqueue(first);
    state.enqueue(second);
    state.enqueue(third);
    // A1 交付后，A2 即使最先醒来也应让 B 取得下一次授权。
    assert_eq!(state.grant(first, 1, now), Some(1));
    assert_eq!(state.grant(second, 1, now), None);
    state.cancel(third);
    assert_eq!(state.grant(second, 1, now), Some(1));
}

/// 线程标识与真实连接一样每个等待者唯一。无需暂停任何系统时钟。
fn requests() -> (Request, Request, Request) {
    let first = thread::current().id();
    let second = thread::spawn(|| thread::current().id()).join().unwrap();
    let third = thread::spawn(|| thread::current().id()).join().unwrap();
    (Request { task: 1, worker: first }, Request { task: 1, worker: second }, Request { task: 2, worker: third })
}
