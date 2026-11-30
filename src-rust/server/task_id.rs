//! 雪花编号以 2024-01-01 UTC 为纪元，正 i64 内依次保存 41 位毫秒、10 位节点和 12 位序列。
//! 活动数据根只有一个受目录锁保护的持久分配器，所以同一根下所有进程共用节点 0。

use std::{
    io,
    time::{SystemTime, UNIX_EPOCH},
};

const EPOCH_MS: u128 = 1_704_067_200_000;
const SEQUENCE_BITS: u32 = 12;
const TIME_SHIFT: u32 = 22;
const SEQUENCE_SIZE: i64 = 1 << SEQUENCE_BITS;
const SEQUENCE_MASK: i64 = SEQUENCE_SIZE - 1;
const WORKER_MASK: i64 = ((1 << TIME_SHIFT) - 1) ^ SEQUENCE_MASK;
const MAX_TIME: i64 = i64::MAX >> TIME_SHIFT;

fn exhausted() -> io::Error {
    io::Error::other("雪花任务编号已用尽")
}

fn pack_snowflake(slot: i64) -> Option<i64> {
    let time = slot >> SEQUENCE_BITS;
    (time <= MAX_TIME).then_some((time << TIME_SHIFT) | (slot & SEQUENCE_MASK))
}

fn ordinal(id: i64) -> i64 {
    ((id >> TIME_SHIFT) << SEQUENCE_BITS) | (id & SEQUENCE_MASK)
}

fn next_at(last: i64, now: i64) -> io::Result<i64> {
    if now > MAX_TIME {
        return Err(exhausted());
    }
    // 高水位可能来自旧记录；
    // 用非零节点位的下界时跨到下一毫秒才会严格递增。
    let after = if last & WORKER_MASK == 0 { ordinal(last) + 1 } else { ((last >> TIME_SHIFT) + 1) << SEQUENCE_BITS };
    pack_snowflake(after.max(now << SEQUENCE_BITS)).ok_or_else(exhausted)
}

/// 时钟回拨或序列耗尽时推进逻辑时钟，不在目录锁内等待物理时钟追上。
pub(super) fn next(last: i64) -> io::Result<i64> {
    let elapsed = SystemTime::now().duration_since(UNIX_EPOCH).map_err(io::Error::other)?;
    let now = i64::try_from(elapsed.as_millis().saturating_sub(EPOCH_MS)).map_err(io::Error::other)?;
    next_at(last, now)
}

/// 游戏分包按序号跨雪花毫秒寻址；
/// 旧日志仍沿用当时持久化的连续正整数。
pub(super) fn member(first: i64, offset: usize, snowflake: bool) -> Option<i64> {
    let offset = i64::try_from(offset).ok()?;
    if first <= 0 {
        return None;
    }
    if !snowflake {
        return first.checked_add(offset);
    }
    if first & WORKER_MASK != 0 {
        return None;
    }
    pack_snowflake(ordinal(first).checked_add(offset)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_time_survives_clock_rollback_and_rolls_over_sequence() -> io::Result<()> {
        let first = next_at(42, 23)?;
        assert_eq!(first, 23 << TIME_SHIFT);
        assert_eq!(next_at(first, 22)?, first + 1);
        let last = first | SEQUENCE_MASK;
        assert_eq!(next_at(last, 22)?, 24 << TIME_SHIFT);
        assert_eq!(member(last, 2, true), Some((24 << TIME_SHIFT) | 1));
        // 原有无标志的日志即使编号位形相同也按旧格式恢复。
        assert_eq!(member(last, 2, false), Some(last + 2));
        Ok(())
    }

    #[test]
    fn respects_foreign_floor_and_signed_limit() -> io::Result<()> {
        let floor = (23 << TIME_SHIFT) | (1 << SEQUENCE_BITS);
        assert_eq!(next_at(floor, 20)?, 24 << TIME_SHIFT);
        assert!(next_at(i64::MAX, 20).is_err());
        assert!(member((MAX_TIME << TIME_SHIFT) | SEQUENCE_MASK, 1, true).is_none());
        Ok(())
    }
}
