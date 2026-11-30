//! 容量目标基于实际已扫描分配量。排序优先最早的可信释放时间，布局服从块依赖。
//! 排程只读取快照。与原文件身份、后续引用有关的判断仍由各来源复查。

use super::{
    Source, State, Usage,
    snapshot::{Item, Snapshot},
};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    time::SystemTime,
};

type Rank = (SystemTime, usize);
// 世代号只在单个任务目录内唯一。不同下载引用相同的世代号时各自排程。
type Generation<'a> = (i64, &'a str);

#[derive(Clone, Copy)]
enum Checkpoint<'a> {
    Data(Generation<'a>),
    Block(Generation<'a>),
    Layout(Generation<'a>),
}

pub(super) fn ordered(snapshot: &Snapshot) -> Vec<usize> {
    let mut last_blocks = HashMap::new();
    let mut bodies = HashMap::new();
    // 先得到符合时间与保留期要求的候选，并记录每一代最后处理的可选块。
    let candidates: Vec<_> =
        snapshot.scoped_items(None).filter_map(|(index, item)| age(item).map(|time| ((time, index), checkpoint(item)))).collect();
    for &(rank, receipt) in &candidates {
        register_dependencies((rank, receipt), (&mut bodies, &mut last_blocks));
    }
    let mut execution: Vec<_> = candidates.into_iter().map(|candidate| schedule(candidate, (&bodies, &last_blocks))).collect();
    // 文件时间相同也用原快照序号排序。延迟项借用所依赖的最后一块的排序键，
    // 因此会紧随该块处理，不必等后面其他任务的文件都清完。
    execution.sort_unstable();
    execution.into_iter().map(|(_, _, index)| index).collect()
}

// 手动清理也先处理正文，再处理块回执和最后的代次布局。相同角色保持原快照顺序。
pub(super) fn manual_order(snapshot: &Snapshot, indices: &mut [usize]) {
    indices.sort_by_key(|index| match checkpoint(&snapshot.items[*index]) {
        Some(Checkpoint::Layout(_)) => 2,
        Some(Checkpoint::Block(_)) => 1,
        _ => 0,
    });
}

fn age(item: &Item) -> Option<SystemTime> {
    // 任一归属缺乏终态时间时不能用文件较旧这一点推测已过保留期。
    // 最新证据决定共同释放时刻。即使多份凭据都已过期，也需要用其中较晚者排序。
    if item.state != State::Safe || item.claims.is_empty() {
        return None;
    }
    item.claims.iter().try_fold(item.stamp.modified, |date, claim| {
        if let Usage::Released(Some(ended)) = claim.usage {
            return Some(date.max(ended));
        }
        None
    })
}

fn checkpoint(item: &Item) -> Option<Checkpoint<'_>> {
    let claim = item.claims.first()?;
    let owner = &claim.owner;
    // 唯有普通下载的已认领回执参与依赖，不能从目录里的未归属文件名补造凭据。
    if owner.source != Source::Download {
        return None;
    }
    // 任务扫描只为验证过的回执登记这些固定叶名。暂存正文则使用另一种叶名。
    let leaf = item.path.file_name()?.to_str()?;
    let task = owner.task?;
    if leaf == "data" {
        // 正文可能在目标卷。以原下载生成的任务/代次/data 凭据匹配该代的检查点。
        let generation = claim.key.strip_suffix("/data")?.rsplit_once('/')?.1;
        return Some(Checkpoint::Data((task, generation)));
    }
    let name = leaf.strip_suffix(".json")?;
    if let Some(generation) = name.strip_prefix("layout-") {
        return Some(Checkpoint::Layout((task, generation)));
    }
    let (generation, _) = name.strip_prefix("block-")?.split_once('-')?;
    Some(Checkpoint::Block((task, generation)))
}

// 每个活动根的任务号唯一。正文在独立目标盘，仍可由同代回执找到其等待位置。
fn register_dependencies<'a>((rank, receipt): (Rank, Option<Checkpoint<'a>>), (bodies, blocks): (&mut Ranks<'a>, &mut Ranks<'a>)) {
    match receipt {
        Some(Checkpoint::Block(key)) => keep_last(blocks, key, rank),
        Some(Checkpoint::Data(key)) => keep_last(bodies, key, rank),
        _ => (),
    }
}

fn keep_last<'a>(last: &mut HashMap<Generation<'a>, Rank>, key: Generation<'a>, rank: Rank) {
    // 枚举顺序来自分页所用快照，和块时间相同的情况在此也用条目序号比较。
    let prior = last.entry(key).or_insert(rank);
    *prior = (*prior).max(rank);
}

type Ranks<'a> = HashMap<Generation<'a>, Rank>;

fn schedule((rank, receipt): (Rank, Option<Checkpoint<'_>>), (bodies, blocks): (&Ranks<'_>, &Ranks<'_>)) -> (Rank, u8, usize) {
    // 凭据的有效到期位置不能早于仍需优先处理的同代正文、同代分块。
    // 最终排序以角色打破依赖平局；其他任务仍按自己原来的到期时间执行。
    let (wait, order) = match receipt {
        Some(Checkpoint::Block(key)) => (bodies.get(&key), 1),
        Some(Checkpoint::Layout(key)) => (bodies.get(&key).max(blocks.get(&key)), 2),
        _ => (None, 0),
    };
    (wait.copied().unwrap_or(rank).max(rank), order, rank.1)
}

impl Snapshot {
    pub(super) fn reported(&self, limit: u64, source: Option<Source>) -> Value {
        let mut report = self.summary(source);
        report["capacity"] = self.capacity_report(limit);
        report
    }

    pub(super) fn capacity_report(&self, limit: u64) -> Value {
        let over = self.allocated().saturating_sub(limit);
        // 快照已检查过全量加法，受保护项子集可直接累计。同一 inode 只计一次。
        let protected =
            self.scoped_items(None).filter(|(_, item)| item.state != State::Safe).map(|(_, item)| item.stamp.allocated).sum::<u64>();
        let mut reasons = capacity_reasons(self, over);
        // 即使测得的部分没有超额，断开的范围仍必须向用户显示。
        if !self.issues.is_empty() {
            reasons.push(json!("Partial"));
        }
        // 报告只涉及已验证的块，遗漏范围单列，不把未知释放换算为零。
        json!({"limit":limit.to_string(),"over":over.to_string(),"protected":protected.to_string(),"reasons":reasons})
    }
}

fn capacity_reasons(snapshot: &Snapshot, over: u64) -> Vec<Value> {
    if over == 0 {
        return Vec::new();
    }
    // 只有占分配空间的状态才可能对当前超额作出贡献，零分配保留件不影响原因摘要。
    let states: BTreeSet<_> =
        snapshot.scoped_items(None).filter(|(_, item)| item.stamp.allocated > 0).map(|(_, item)| item.state).collect();
    states.into_iter().map(|state| json!(state)).collect()
}

#[cfg(test)]
mod tests;
