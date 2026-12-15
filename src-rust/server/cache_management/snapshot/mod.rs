//! 先归并同一设备上的 inode，再按业务任务固定顺序，摘要和各页使用同一份文件清单。
mod item;
#[cfg(test)]
mod tests;
mod totals;

use super::{Inventory, Source, State};
use item::GroupKey;
pub(super) use item::Item;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, btree_map::Entry},
    io,
    time::{Duration, SystemTime},
};
pub(super) use totals::SOURCES;
use totals::Totals;

pub(super) const PAGE_SIZE: usize = 50;

struct DisplayRow {
    // first 是原始条目序号，不是当前行号；只有原始序号能进入清理预览。
    first: usize,
    allocated: u64,
    count: usize,
    game_download_block: bool,
}

#[derive(Default)]
struct Display {
    rows: Vec<DisplayRow>,
    // 仅为可选择的合并行存储成员索引，单项行和受保护行无需成员数组。
    members: BTreeMap<usize, Vec<usize>>,
}

impl Display {
    fn build(items: &[Item]) -> Self {
        let mut display = Self::default();
        let mut rows = BTreeMap::new();
        // 下载块用空名称作分组键，普通文件仍按文件名的原始字节区分。
        // 状态、原因和共享标记必须一致，才能共用一行的清理说明与空间估算。
        for (index, item) in items.iter().enumerate() {
            let group = item.group();
            let name = item.display_name_key(group.0);
            let key = (group, name, item.state, item.reason.as_str(), item.stamp.directory, item.shared());
            let slot = rows.entry(key).or_insert_with(|| {
                let slot = display.rows.len();
                // 缺少名称键只表示显示为下载块，不改变成员的文件名或资格。
                display.rows.push(DisplayRow { first: index, allocated: 0, count: 0, game_download_block: name.is_none() });
                slot
            });
            let row = &mut display.rows[*slot];
            // 展示行是已验证总量的无重复子集，保留首个原始编号及遍历顺序。
            row.allocated += item.stamp.allocated;
            row.count += 1;
            if row.count > 1 && item.state.selectable() {
                display.members.entry(row.first).or_insert_with(|| vec![row.first]).push(index);
            }
        }
        display
    }
}

pub(super) struct Snapshot {
    pub items: Vec<Item>,
    // 日志位置固定，活动数据目录迁移不应更换日志的复核锚点。
    anchor: Option<super::release::Anchor>,
    log_anchor: Option<super::release::Anchor>,
    // 局部错误随同一份快照返回，不能由读取明细这一动作清空。
    pub issues: Vec<String>,
    pub(super) issue_codes: Vec<(usize, &'static str)>,
    totals: Totals,
    display: Display,
}

impl Snapshot {
    // 选择只接收快照本身生成的数字编号。具体删除资格仍需在业务锁内复核。
    pub(super) fn selected(&self, id: &str, source: Option<Source>) -> io::Result<(usize, &Item)> {
        let index = item_index(id)?;
        // 对合法数字仍检查本轮的范围和删除状态。
        let row = self.items.get(index);
        row.filter(|item| item.state.selectable() && Source::in_scope(item.group().0, source))
            .map(|item| (index, item))
            .ok_or_else(|| io::Error::other("扫描条目编号无效或不可选择"))
    }

    pub(super) fn build(found: Inventory, now: SystemTime, period: Duration) -> io::Result<Self> {
        let known = found.entries.into_iter().map(|entry| Item::known(entry, now, period));
        let unknown = found.unclaimed.into_iter().map(Item::unknown);
        // 未登记硬链接可能与任务文件同源，须进入同一次物理归并。
        let files = physical_files(known.chain(unknown));
        let mut totals = Totals::default();
        let mut items: Vec<_> = files.into_values().collect();
        // 去重完成后才能评估硬链接和全部引用，提前计数会高估回收空间。
        for item in &mut items {
            item.finish();
        }
        // 同组以原始路径字节决定显示顺序，同名的分卷也有确定位置。
        items.sort_by(|a, b| a.group().cmp(&b.group()).then_with(|| a.path.cmp(&b.path)));
        for (index, item) in items.iter().enumerate() {
            totals.count(index, item)?;
        }
        // 必须先验证全快照累计值；展示合计才可以不再逐项检查子集加法溢出。
        let display = Display::build(&items);
        Ok(Self {
            items,
            anchor: found.anchor,
            log_anchor: found.log_anchor,
            totals,
            display,
            issues: found.issues,
            issue_codes: found.issue_codes,
        })
    }

    pub(super) fn anchor_for(&self, source: Source) -> Option<&super::release::Anchor> {
        match source {
            Source::Logs => self.log_anchor.as_ref(),
            _ => self.anchor.as_ref(),
        }
    }

    pub(super) fn allocated(&self) -> u64 {
        self.totals.allocated()
    }

    pub(super) fn summary(&self, source: Option<Source>) -> Value {
        self.totals.summary(source, self.display_rows(source).len())
    }

    // 分类页只是原展示行的连续区间；行号和成员号仍指向同一个快照。
    pub(super) fn page(&self, source: Option<Source>, offset: usize) -> io::Result<Value> {
        paged(self.display_rows(source), offset, |row| {
            let item = &self.items[row.first];
            item.row(row, &self.totals.groups[&item.group()])
        })
    }

    pub(super) fn scoped_items(&self, source: Option<Source>) -> impl Iterator<Item = (usize, &Item)> {
        let range = source_range(&self.items, source, |item| item.group().0);
        range.clone().zip(&self.items[range])
    }

    fn display_rows(&self, source: Option<Source>) -> &[DisplayRow] {
        let rows = &self.display.rows;
        &rows[source_range(rows, source, |row| self.items[row.first].group().0)]
    }

    pub(super) fn members(&self, id: &str, offset: usize) -> io::Result<Value> {
        // 查找代表编号，而不是把客户端给出的编号当作展示数组下标。
        let first = item_index(id)?;
        let members = self.display.members.get(&first).ok_or_else(|| io::Error::other("该缓存编号不是可选择的合并行"))?;
        paged(members, offset, |&index| json!({"id":index.to_string(),"allocated":self.items[index].stamp.allocated.to_string()}))
    }
}

fn source_range<T>(rows: &[T], source: Option<Source>, category: impl Fn(&T) -> Option<Source>) -> std::ops::Range<usize> {
    // 日志排在最后，缺省范围仍包含无归属条目；指定分类时两个边界都二分定位。
    match source {
        Some(key) => {
            let key = Some(key);
            rows.partition_point(|row| category(row) < key)..rows.partition_point(|row| category(row) <= key)
        }
        None => 0..rows.partition_point(|row| category(row) < Some(Source::Logs)),
    }
}

pub(super) fn item_index(id: &str) -> io::Result<usize> {
    let index = id.parse::<usize>().map_err(|_| io::Error::other("快照条目编号需要十进制数字"))?;
    if id.starts_with('+') || (id.len() > 1 && id.starts_with('0')) {
        return Err(io::Error::other("快照条目编号形式无效"));
    }
    Ok(index)
}

fn paged<T>(rows: &[T], offset: usize, render: impl FnMut(&T) -> Value) -> io::Result<Value> {
    // 恰好到达末尾返回空页，越界游标仍然报错。
    let tail = rows.get(offset..).ok_or_else(|| io::Error::other("扫描页游标无效"))?;
    let items: Vec<_> = tail.iter().take(PAGE_SIZE).map(render).collect();
    let end = offset + items.len();
    let next = (end < rows.len()).then_some(end);
    Ok(Value::Object([("items".into(), Value::Array(items)), ("next".into(), json!(next))].into_iter().collect()))
}

fn physical_files(items: impl Iterator<Item = Item>) -> BTreeMap<(u64, u64), Item> {
    let mut files: BTreeMap<(u64, u64), Item> = BTreeMap::new();
    // 父子登记、挂载别名和硬链接都使用同一物理键，挂载身份仍随原凭据保留。
    for item in items {
        match files.entry((item.stamp.device, item.stamp.inode)) {
            Entry::Occupied(mut previous) => previous.get_mut().merge(item),
            Entry::Vacant(slot) => {
                slot.insert(item);
            }
        }
    }
    files
}
