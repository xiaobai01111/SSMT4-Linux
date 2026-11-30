//! 同一对账错误可能每隔一两秒重现。
//! 只缓存指纹和单调时间，不保留错误正文。
use std::{
    collections::VecDeque,
    hash::{DefaultHasher, Hash, Hasher},
    sync::Mutex,
    time::{Duration, Instant},
};

static SEEN: Mutex<VecDeque<(u64, Instant)>> = Mutex::new(VecDeque::new());

fn fingerprint(module: &str, task: Option<i64>, cause: &str) -> u64 {
    let mut key = DefaultHasher::new();
    (module, task, cause).hash(&mut key);
    key.finish()
}

pub(super) fn first(module: &str, task: Option<i64>, cause: &str) -> bool {
    let key = fingerprint(module, task, cause);
    let now = Instant::now();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    // 清理过期项后相同错误再次可见；容量只依赖上限，不依赖任务总数。
    seen.retain(|(_, time)| now.saturating_duration_since(*time) < Duration::from_secs(60));
    if seen.iter().any(|(id, _)| *id == key) {
        return false;
    }
    if seen.len() >= 256 {
        seen.pop_front();
    }
    seen.push_back((key, now));
    true
}
