//! 已派单元、累计预算与选源在一份小快照内一起提交，不重写传输记录或已确认块。

use super::{Generation, TransferJournal, invalid};
use crate::server::task_cache as cache;
use serde::{Deserialize, Serialize};
use std::{
    borrow::Cow,
    fs::File,
    io::{self, BufReader},
    path::Path,
};

const INITIAL: &str = "retry.json";

// 初始代使用固定文件名；之后每代各写一份，提交中断不会挤掉上一代。
fn journal_name(generation: i64) -> Cow<'static, str> {
    if generation == 0 { INITIAL.into() } else { format!("retry-{generation}.json").into() }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct RetryState {
    /// 同一轮只增不减。成功的工作单元移除明细，但不会返还已消耗的总预算。
    pub(in super::super) used: u8,
    // 已观察到当前源额度耗尽。只有这一事实而非单纯的崩溃重放次数代表网络异常。
    #[serde(default)]
    pub(in super::super) exhausted: bool,
    // 旧耗尽记录只有布尔位；新错误在末次回执提交时保存，早于外层任务暂停事务。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(in super::super) exhaustion_reason: Option<String>,
    // 用户继续优先尝试暂停前的镜像，避免为可续传的文件盲目换代。
    #[serde(default)]
    pub(in super::super) first_source: i64,
    // 下一次请求直接从这个序号开始。此前结束的源保留失败原因。
    pub(in super::super) active_source: i64,
    pub(in super::super) failures: Vec<SourceFailure>,
    pub(in super::super) units: Vec<UnitRetry>,
    pub(in super::super) sources: Vec<SourceCooldown>,
}

/// 顺序流和探测没有字节偏移，只有分块使用文件偏移作为键。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in super::super) enum Unit {
    Probe,
    Stream,
    Block(i64),
}

/// 单元成功前保留次数，截止过去只恢复资格，已用次数不被清零。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct UnitRetry {
    pub(in super::super) source: i64,
    pub(in super::super) unit: Unit,
    pub(in super::super) attempts: u8,
    #[serde(default)]
    pub(in super::super) observed_retries: u8,
    /// 发出前持久登记。异常退出后此位要求下一次请求先消耗新的预算。
    pub(in super::super) issued: bool,
    // UTC 仅在持久化和重建时参与计算。
    pub(in super::super) utc_ms: i64,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SourceCooldown {
    pub(in super::super) source: i64,
    /// 源级截止不能被不同工作单元的正常返回复位。
    pub(in super::super) utc_ms: Option<i64>,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in super::super) struct SourceFailure {
    pub(in super::super) source: i64,
    pub(in super::super) detail: String,
    // 旧日志没有结构化类别，不能根据展示用诊断猜测它是网络错误。
    #[serde(default)]
    pub(in super::super) recoverable: bool,
}

// 所有序号均相对于创建任务时保存的来源列表，不能用当前活动源数代替。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal<S> {
    key: Generation,
    source_count: usize,
    state: S,
}

fn includes_source(count: usize, source: i64) -> bool {
    usize::try_from(source).is_ok_and(|index| index < count)
}

impl UnitRetry {
    fn valid(&self, used: u8) -> bool {
        // 首次派发可以尚未消耗重试次数；非在途状态的明细必须已有失败次数。
        let attempts = self.attempts <= used.min(3) && (self.issued || self.attempts != 0);
        attempts && self.observed_retries <= self.attempts && self.utc_ms >= 0 && !matches!(self.unit, Unit::Block(offset) if offset < 0)
    }
}

// 校验时不分配第二份映射。只与前面已通过校验的项比键，不改变日志顺序。
fn valid_rows<T, K: PartialEq>(rows: &[T], key: impl Fn(&T) -> K, valid: impl Fn(&T) -> bool) -> bool {
    rows.iter().enumerate().all(|(i, row)| {
        let current = key(row);
        valid(row) && !rows[..i].iter().any(|prior| key(prior) == current)
    })
}

impl RetryState {
    fn valid_units(&self, source_count: usize) -> bool {
        // 同一来源的探测、流和各个偏移是独立的预算单元。
        valid_rows(&self.units, |r| (r.source, r.unit), |r| includes_source(source_count, r.source) && r.valid(self.used))
    }

    fn valid_cooldowns(&self, source_count: usize) -> bool {
        valid_rows(&self.sources, |r| r.source, |r| includes_source(source_count, r.source) && r.utc_ms.is_none_or(|t| t >= 0))
    }

    // 来源序号须落在原请求中。重复键不能在重建网络层映射时静默覆盖。
    pub(super) fn validate(&self, source_count: usize) -> io::Result<()> {
        if !includes_source(source_count, self.active_source) || !includes_source(source_count, self.first_source) || self.used > 12 {
            return Err(invalid("重试总预算或活动来源无效"));
        }
        if !self.valid_units(source_count) {
            return Err(invalid("重试单元无效或重复"));
        }
        if !self.valid_cooldowns(source_count) {
            return Err(invalid("来源冷却无效或重复"));
        }
        if !valid_rows(&self.failures, |r| r.source, |r| includes_source(source_count, r.source)) {
            return Err(invalid("来源失败凭据无效或重复"));
        }
        Ok(())
    }

    fn restores_failures(&self, saved: Vec<SourceFailure>) -> Cow<'_, Self> {
        // 源耗尽后网络层可能已取走展示用的错误列表，但不能抹去已经提交的凭据。
        let missing = saved.into_iter().filter(|old| !self.failures.iter().any(|current| current.source == old.source));
        let mut result = Cow::Borrowed(self);
        for failure in missing {
            result.to_mut().failures.push(failure);
        }
        // 没有漏项时直接借用调用方的快照，既不克隆，也不改变它的原始顺序。
        if let Cow::Owned(state) = &mut result {
            state.failures.sort_unstable_by_key(|f| f.source);
        }
        result
    }

    fn precedes(&self, other: &Self) -> bool {
        // 换代不补充总预算，也不能回到已经耗尽的来源。
        let order = |source| (source < self.first_source, source);
        self.first_source == other.first_source && self.used <= other.used && order(self.active_source) <= order(other.active_source)
    }
}

impl Journal<RetryState> {
    fn validate(&self, key: Generation) -> io::Result<()> {
        // 相同任务的旧代也不能重放，否则会返还预算或再次发出已执行的请求。
        if self.key != key {
            return Err(invalid("重试凭据的任务或代号不符"));
        }
        self.state.validate(self.source_count)
    }

    fn already_prepared(&self, key: Generation, prior: &Self) -> io::Result<bool> {
        self.validate(key)?;
        if self.source_count != prior.source_count || !self.state.precedes(&prior.state) {
            return Err(invalid("新代预备预算与当前代冲突"));
        }
        // 旧代在预备快照落盘后仍可能推进，只有完全相同才能省略重写。
        Ok(self.state == prior.state)
    }

    // 换代可能在切换正文提交点之前崩溃。旧轮预备文件不能在显式重开后覆盖较低的新预算。
    fn discard_prepared(&self, dir: &Path) -> io::Result<()> {
        let Some(number) = self.key.number.checked_add(1) else {
            return Ok(());
        };
        let next = Generation { number, ..self.key };
        let name = journal_name(number);
        if let Some(prepared) = load_journal(dir, &name)? {
            prepared.already_prepared(next, self)?;
            cache::remove_file(dir, &name)?;
        }
        Ok(())
    }
}

// 截断或非普通文件视为本任务的损坏；设备或权限错误仍交给上层处理。
fn load_journal(dir: &Path, name: &str) -> io::Result<Option<Journal<RetryState>>> {
    match cache::read_json(dir, name) {
        Err(e) if e.kind() == io::ErrorKind::UnexpectedEof || (e.kind() == io::ErrorKind::Other && e.raw_os_error().is_none()) => {
            Err(invalid("重试凭据不完整或不是普通文件"))
        }
        result => result,
    }
}

fn required(dir: &Path, name: &str, key: Generation) -> io::Result<Journal<RetryState>> {
    let journal = load_journal(dir, name)?.ok_or_else(|| invalid("已登记任务缺少重试凭据"))?;
    journal.validate(key)?;
    Ok(journal)
}

// 当前代预算既用于续传也用于重启后的历史展示，核准后只登记为占用。
pub(super) fn inspect(dir: &File, key: Generation, source_count: usize) -> io::Result<(Cow<'static, str>, File)> {
    let name = journal_name(key.number);
    let file = cache::open_record(dir, name.as_ref().as_ref())?.ok_or_else(|| invalid("已登记任务缺少重试凭据"))?;
    let saved: Journal<RetryState> = serde_json::from_reader(BufReader::new(&file))?;
    saved.validate(key)?;
    if saved.source_count != source_count {
        return Err(invalid("重试凭据与原始请求的来源数不符"));
    }
    Ok((name, file))
}

// 只在建立及重放布局时核对原始源序号，不在每个块的回执路径重复加载预算。
pub(super) fn check_source(dir: &Path, key: Generation, source: i64) -> io::Result<()> {
    let budget = required(dir, &journal_name(key.number), key)?;
    if includes_source(budget.source_count, source) { Ok(()) } else { Err(invalid("检查点来源不属于原始请求")) }
}

// transfer.json 是创建任务的最后一步。在此之前已经落盘的初始快照允许幂等重放。
pub(super) fn initialize(dir: &Path, key: Generation, sources: usize) -> io::Result<()> {
    let state = RetryState::default();
    state.validate(sources)?;
    if key.number != 0 {
        return Err(invalid("不能为已有代号重新初始化预算"));
    }
    if let Some(saved) = load_journal(dir, INITIAL)? {
        if saved.key != key || saved.source_count != sources || saved.state != state {
            return Err(invalid("已有其他重试凭据，不能初始化预算"));
        }
        return Ok(());
    }
    cache::write_json(dir, INITIAL, &Journal { key, source_count: sources, state })
}

// 先准备新代的小快照，再提交正文身份；两次写入之间崩溃时仍可按旧代完整恢复。
pub(super) fn advance(dir: &Path, previous: Generation, next: Generation) -> io::Result<()> {
    if next.task != previous.task || previous.number.checked_add(1) != Some(next.number) {
        return Err(invalid("不能跨越重试日志的任务或代号"));
    }
    let prior = required(dir, &journal_name(previous.number), previous)?;
    let name = journal_name(next.number);
    if let Some(prepared) = load_journal(dir, &name)?
        && prepared.already_prepared(next, &prior)?
    {
        return Ok(());
    }
    cache::write_json(dir, &name, &Journal { key: next, ..prior })
}

impl TransferJournal {
    /// 审核新旧预算，不复制已完成的单元，也不把整个下载任务快照写回。
    pub(in super::super) fn save_retry(&self, key: Generation, state: &RetryState) -> io::Result<()> {
        self.with_record(key, |dir, record| {
            record.writable()?;
            let name = journal_name(key.number);
            let saved = required(dir, &name, key)?;
            state.validate(saved.source_count)?;
            if !saved.state.precedes(state) {
                return Err(invalid("不能回退重试预算或活动来源"));
            }
            if state == &saved.state {
                return Ok(());
            }
            let state = state.restores_failures(saved.state.failures);
            cache::write_json(dir, &name, &Journal { key, source_count: saved.source_count, state })
        })
    }

    /// 先重开预算，再由控制器提交 Pause 或 Run。两次写入间崩溃仍保有网络暂停。
    pub(in super::super) fn reset_network_retry(&self, key: Generation) -> io::Result<usize> {
        self.with_record(key, |dir, record| {
            if (record.phase, record.intent) != (super::Phase::Paused, super::Intent::NetworkPause) {
                return Err(invalid("只有网络暂停的任务可重新分配重试次数"));
            }
            let name = journal_name(key.number);
            let mut journal = required(dir, &name, key)?;
            let source = journal.state.active_source;
            journal.discard_prepared(dir)?;
            let first = usize::try_from(source).map_err(io::Error::other)?;
            // 重新分配的是本地尝试次数，不能据此绕过服务端已给出的有效 Retry-After。
            let mut sources = std::mem::take(&mut journal.state.sources);
            sources.retain(|row| row.utc_ms.is_some());
            journal.state = RetryState { first_source: source, active_source: source, sources, ..Default::default() };
            cache::write_json(dir, &name, &journal)?;
            Ok(first)
        })
    }

    pub(in super::super) fn load_retry(&self, key: Generation) -> io::Result<RetryState> {
        self.with_record(key, |dir, _record| Ok(required(dir, &journal_name(key.number), key)?.state))
    }
}

pub(super) fn generation(name: &str) -> Option<i64> {
    if name == INITIAL {
        return Some(0);
    }
    let text = name.strip_prefix("retry-")?.strip_suffix(".json")?;
    // 只有不带正号及前导零的正代号才是写入方生成的名字。
    if !matches!(text.as_bytes().first(), Some(b'1'..=b'9')) {
        return None;
    }
    text.parse::<i64>().ok()
}

fn discard_key(key: Generation, name: &str) -> Option<Generation> {
    let number = generation(name)?;
    (number <= key.number).then_some(Generation { number, ..key })
}

// 只枚举真实存在的旧快照，不按代号上界生成文件名。每份预算还须与冻结请求核合。
pub(super) fn inspected_generations(
    dir: &File,
    (key, sources): (Generation, usize),
    mut visit: impl FnMut(&str, &File) -> io::Result<()>,
) -> io::Result<()> {
    use crate::server::{filesystem::descriptor, game_install::retire::candidate};
    for entry in std::fs::read_dir(descriptor(dir))? {
        let name = entry?.file_name();
        let Some(saved) = name.to_str().and_then(|n| discard_key(key, n)) else {
            continue;
        };
        // 伪造规范文件名仍不是授权：inspect 同时检查所有者、代号、来源数和预算结构。
        if let Some((leaf, file)) = candidate(inspect(dir, saved, sources))? {
            visit(leaf.as_ref(), &file)?;
        }
    }
    Ok(())
}

pub(super) fn discard(dir: &Path, key: Generation, name: &str) -> io::Result<()> {
    let Some(owned_key) = discard_key(key, name) else {
        return Ok(());
    };
    // 名字规范还不够；内容无法证明属于该任务时不删除。
    match load_journal(dir, name) {
        Ok(Some(saved)) if saved.validate(owned_key).is_ok() => cache::remove_file(dir, name),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::InvalidData => Ok(()),
        Err(e) => Err(e),
    }
}
