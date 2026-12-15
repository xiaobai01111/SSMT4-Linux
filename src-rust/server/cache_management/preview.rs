//! 预览只保存当前快照内的序号。每次改变选择就签发新的预览号，确认不能扩大到其他文件。
use super::{Source, State, clean::Batch, snapshot::Snapshot};
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::SystemTime;
use std::{collections::BTreeSet, io, sync::Arc};

#[derive(Copy, Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase")]
pub(super) enum Mode {
    Selected,
    AllUnused,
}

pub(super) struct Preview {
    // 这是最新草稿的版本号，服务端在每次有效追加时更新。
    pub id: String,
    mode: Mode,
    source: Option<Source>,
    // 排序与原快照一致，跨页追加的顺序不能改变正文和凭据的依赖次序。
    indices: BTreeSet<usize>,
    // 任务跨越数页只在确认信息中计数一次。
    groups: BTreeSet<(Option<Source>, Option<i64>)>,
    files: usize,
    estimated: u64,
    retained: u64,
    retained_items: usize,
}

impl Preview {
    pub(super) fn valid_batch(ids: &[String]) -> bool {
        (1..=96).contains(&ids.len())
    }

    pub fn new(id: String, (mode, source): (Mode, Option<Source>), snapshot: &Snapshot) -> Self {
        let mut draft = Self {
            id,
            mode,
            source,
            indices: BTreeSet::new(),
            groups: BTreeSet::new(),
            files: 0,
            estimated: 0,
            retained: 0,
            retained_items: 0,
        };
        // 全部未使用也只枚举所选分类；缺省范围不取得日志的授权。
        if mode == Mode::AllUnused {
            for (index, item) in snapshot.scoped_items(source).filter(|(_, i)| i.state.selectable()) {
                draft.include(index, item);
            }
        }
        draft
    }

    fn include(&mut self, index: usize, item: &super::snapshot::Item) {
        if !self.indices.insert(index) {
            return;
        }
        self.groups.insert(item.group());
        self.files += usize::from(!item.stamp.directory);
        // 快照对全部物理对象用 checked_add 计量，各无重复子集不会超过已验证总量。
        self.estimated += item.estimate();
        if item.state == State::Retained {
            self.retained += item.stamp.allocated;
            self.retained_items += 1;
        }
    }

    pub fn append(&mut self, (ids, next): (Vec<String>, String), snapshot: &Snapshot) -> io::Result<()> {
        if self.mode != Mode::Selected || !Self::valid_batch(&ids) {
            return Err(io::Error::other("选择批次数量或模式无效"));
        }
        // 全批先验证后修改，未知 ID 混入一批时保留之前已确认的草稿和编号。
        let rows: Vec<_> = ids.iter().map(|id| snapshot.selected(id, self.source)).collect::<io::Result<_>>()?;
        // 同一个 ID 在多页重复出现时保留其原有一次计量。
        let before = self.indices.len();
        for (index, item) in rows {
            self.include(index, item);
        }
        if self.indices.len() != before {
            self.id = next;
        }
        Ok(())
    }

    // 预计可释放量与保留期内占用分别发送，二者不能相加。
    pub fn summary(&self) -> Value {
        json!({"previewId":self.id,"projects":self.groups.len(),"items":self.indices.len(),"files":self.files,
            "estimated":self.estimated.to_string(),"retained":self.retained.to_string(),"retainedItems":self.retained_items})
    }

    pub fn confirm(&self, snapshot: Arc<Snapshot>, confirmed: bool) -> io::Result<Batch> {
        // 空预览没有可供执行的条目，也不分配清理操作号。
        if self.indices.is_empty() {
            return Err(io::Error::other("预览中没有可清理项目"));
        }
        if !confirmed && (self.mode == Mode::AllUnused || self.retained_items > 0) {
            return Err(io::Error::other("该预览需要用户明确确认"));
        }
        // 用户可以放行预览中的保留项。快照 Safe 后来转为 Retained 仍需重新确认。
        Ok(Batch::manual(snapshot, self.indices.iter().copied().collect(), self.retained_items > 0))
    }
}

impl super::Host {
    // 新预览取代旧草稿，但不会产生任何磁盘操作。
    pub(super) fn preview(&self, scan: &str, scope: (Mode, Option<Source>)) -> io::Result<Value> {
        let mut run = self.lock()?;
        run.available()?;
        run.require(scan)?;
        let next = run.next_id(SystemTime::now())?;
        let preview = Preview::new(next, scope, run.snapshot()?);
        let summary = preview.summary();
        run.preview = Some(preview);
        Ok(summary)
    }

    // 将所有条目在原快照核对，成功后才替换确认号。
    pub(super) fn extend_preview(&self, id: &str, ids: Vec<String>) -> io::Result<Value> {
        let mut run = self.lock()?;
        let snapshot = Arc::clone(run.snapshot()?);
        let next = run.next_id(SystemTime::now())?;
        let preview = run.draft(id)?;
        preview.append((ids, next), &snapshot)?;
        Ok(preview.summary())
    }

    pub(super) fn confirm(&self, id: &str, confirmed: bool) -> io::Result<Value> {
        let mut run = self.lock()?;
        // 原执行回执丢失时复用相同预览创建的操作，不重新授权删除。
        if let Some(existing) = run.clean.as_ref().and_then(|op| op.repeated(id)) {
            return Ok(existing);
        }
        run.available()?;
        let snapshot = Arc::clone(run.snapshot()?);
        let batch = run.draft(id)?.confirm(snapshot, confirmed)?;
        self.enqueue(&mut run, id, batch)
    }
}
