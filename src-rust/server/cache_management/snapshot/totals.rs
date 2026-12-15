//! 同一物理对象仅记一次。每个分组、状态和整盘小计都使用受检整数。
use super::{GroupKey, Item, Source, State};
use serde_json::{Value, json};
use std::{collections::BTreeMap, io};

pub(in crate::server::cache_management) const SOURCES: [Source; 5] =
    [Source::Download, Source::GameInstall, Source::Proton, Source::ResourceUpdater, Source::Logs];

fn add(total: &mut u64, amount: u64) -> io::Result<()> {
    *total = total.checked_add(amount).ok_or_else(|| io::Error::other("缓存容量统计溢出"))?;
    Ok(())
}

#[derive(Default)]
pub(super) struct Size {
    // 仅分组小计使用首个条目编号，零项来源不参与分页。
    pub first: usize,
    pub files: u64,
    pub allocated: u64,
}

impl Size {
    fn count(&mut self, item: &Item) -> io::Result<()> {
        // 未进入的目录报告自身分配量，不把它伪装为一个已扫描正文文件。
        add(&mut self.files, u64::from(!item.stamp.directory))?;
        add(&mut self.allocated, item.stamp.allocated)
    }
}

#[derive(Default)]
struct Scope {
    total: Size,
    estimated: u64,
    shared: u64,
    items: usize,
    groups: usize,
    // 可选项独立计数，零字节候选也能启用相应清理按钮。
    safe_items: u64,
    retained_items: u64,
    // shared 是附加说明，与状态字节重叠，不能再叠加到总量。
    states: BTreeMap<State, u64>,
}

#[derive(Default)]
pub(super) struct Totals {
    // 日志不计入默认视图或后台容量目标；未知项只计入默认视图。
    cache: Scope,
    sources: BTreeMap<Source, Scope>,
    pub groups: BTreeMap<GroupKey, Size>,
}

impl Totals {
    pub(super) fn allocated(&self) -> u64 {
        self.cache.total.allocated
    }

    pub(super) fn count(&mut self, index: usize, item: &Item) -> io::Result<()> {
        // 分组在扫描排序后只出现一次首行；分类和默认范围复用该判断。
        let group = item.group();
        let size = self.groups.entry(group).or_insert_with(|| Size { first: index, ..Size::default() });
        size.count(item)?;
        let first = size.first == index;
        if let Some(source) = group.0 {
            self.sources.entry(source).or_default().count(item, first)?;
        }
        if Source::in_scope(group.0, None) {
            self.cache.count(item, first)?;
        }
        Ok(())
    }

    pub(super) fn summary(&self, source: Option<Source>, display_rows: usize) -> Value {
        let empty = Scope::default();
        let scope = source.map_or(&self.cache, |key| self.sources.get(&key).unwrap_or(&empty));
        // 左侧来源占用不随右侧范围而缩小，和所选分类的统计同时返回。
        scope.summary(display_rows, SOURCES.map(|key| self.source(key)))
    }

    // 空分类仍返回零小计，使页面能区别「尚未扫描」和「扫描后没有文件」。
    fn source(&self, source: Source) -> Value {
        let zero = Size::default();
        let size = self.sources.get(&source).map_or(&zero, |scope| &scope.total);
        json!({"source":source,"files":size.files,"allocated":size.allocated.to_string()})
    }
}

impl Scope {
    fn count(&mut self, item: &Item, first: bool) -> io::Result<()> {
        // 条目来自有界快照；分组只在其第一个原始条目上计数。
        self.items += 1;
        self.groups += usize::from(first);
        self.total.count(item)?;
        add(&mut self.safe_items, u64::from(item.state == State::Safe))?;
        add(&mut self.retained_items, u64::from(item.state == State::Retained))?;
        add(&mut self.estimated, item.estimate())?;
        if item.shared() {
            add(&mut self.shared, item.stamp.allocated)?;
        }
        add(self.states.entry(item.state).or_default(), item.stamp.allocated)
    }

    // 缺少某种状态表示该状态的已知小计为零，局部失败另由摘要带回。
    fn state_bytes(&self, state: State) -> u64 {
        let bytes = self.states.get(&state);
        bytes.copied().unwrap_or_default()
    }

    fn summary(&self, display_rows: usize, sources: [Value; SOURCES.len()]) -> Value {
        let amount = |state| self.state_bytes(state).to_string();
        // 容量用十进制字符串跨越 JS 的安全整数边界。估算只承诺当前可观察的分配块。
        json!({"files":self.total.files,"items":self.items,"displayRows":display_rows,
            "groups":self.groups,"safeItems":self.safe_items,"retainedItems":self.retained_items,
            "allocated":self.total.allocated.to_string(),"estimated":self.estimated.to_string(),
            "safe":amount(State::Safe),"retained":amount(State::Retained),"unknown":amount(State::Unknown),
            "inUse":amount(State::InUse),"recoveryRequired":amount(State::RecoveryRequired),
            "shared":self.shared.to_string(),"estimateBasis":"allocatedBlocks","sources":sources})
    }
}
