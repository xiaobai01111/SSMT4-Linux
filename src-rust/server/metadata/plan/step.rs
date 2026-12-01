//! 断点续作只承认登记的前态、已校验的后态，或业务域证明的中间态。
use super::*;
use serde::{Deserialize, Serialize};

/// 同时绑定当前源和候选头；两侧只要有一侧改变，用户的确认即过期。
#[derive(Serialize, Deserialize, PartialEq)]
pub(super) struct Source {
    value: Option<String>,
    /// 损坏文件没有业务值时，原件摘要仍可辨别它是否被第三方更换。
    pub witness: Option<String>,
    /// “不能读取”不是删除；失败原因也属于用户看到并确认的现场。
    reason: Option<String>,
    head: Option<String>,
    /// 即使两次业务保存恰好得到相同内容，也不能跨越中间代次。
    generation: i64,
}
impl Source {
    pub fn from(row: &Row) -> Self {
        Self {
            value: row.actual.clone(),
            witness: row.witness.clone(),
            reason: row.reason.clone(),
            head: row.trusted.clone(),
            generation: row.generation,
        }
    }
    pub fn layout(report: &Report) -> Option<Self> {
        // 仅绑定决定本批目标的活动布局，不把无关 origin 的变化绑定到原生选择。
        report.rows.iter().find(|r| r.kind == "layout" && r.key == "active" && r.source == "trusted").map(Self::from)
    }
    fn matches(&self, row: &Row) -> bool {
        self.value == row.actual
            && self.witness == row.witness
            && self.reason == row.reason
            && self.head == row.trusted
            && self.generation == row.generation
    }
}

/// 执行状态单独存放，不能仅凭目标文件存在就推断已成功发布。
pub(super) struct Step {
    pub id: String,
    pub item: Item,
    pub accept: bool,
    /// 受管步骤的前态在整批完成前保留，不被阶段性回读替换。
    pub before: Source,
    pub target: Option<String>,
    pub done: bool,
}
impl Step {
    fn from_row(store: &Store, row: &rusqlite::Row) -> io::Result<Self> {
        let target: Option<String> = row.get(5).map_err(sql)?;
        // 没有目标对象代表已确认删除，不是未读出的空值。
        let value = match &target {
            Some(d) => objects::value(&store.objects, d)?,
            None => serde_json::json!({"formatVersion":1,"deleted":true}),
        };
        let kind = row.get(1).map_err(sql)?;
        let key = row.get(2).map_err(sql)?;
        let id = row.get(0).map_err(sql)?;
        let accept = row.get::<_, String>(3).map_err(sql)? == "accept";
        let encoded: String = row.get(4).map_err(sql)?;
        let before = serde_json::from_str(&encoded)?;
        let done = row.get(6).map_err(sql)?;
        Ok(Self { id, item: Item { kind, key, value }, accept, before, target, done })
    }
    pub fn load(store: &Store) -> io::Result<Vec<Self>> {
        const LOAD: &str = "SELECT id,kind,key,action,source,target,done FROM steps ORDER BY ordinal";
        let mut stmt = store.db.prepare(LOAD).map_err(sql)?;
        let mut rows = stmt.query([]).map_err(sql)?;
        let mut batch = Vec::new();
        while let Some(row) = rows.next().map_err(sql)? {
            batch.push(Self::from_row(store, row)?);
        }
        Ok(batch)
    }
    /// 从活动投影取原值；备份候选不等于待替换的现场原件。
    pub fn actual<'a>(&self, r: &'a Report) -> Option<&'a Item> {
        r.snapshot.items.iter().find(|i| i.kind == self.item.kind && i.key == self.item.key)
    }
    /// 对同一业务键，备份行的候选摘要不能代表正式可信头。
    fn trusted<'a>(&self, report: &'a Report) -> Option<&'a Row> {
        report.rows.iter().find(|r| r.kind == self.item.kind && r.key == self.item.key && r.source == "trusted")
    }
    pub fn reached(&self, report: &Report) -> bool {
        let blocked = self.trusted(report).is_some_and(|r| matches!(r.state.as_str(), "unavailable" | "runtime-pending"));
        // 秘密不会进入恢复对象，业务投影相同即可；不可读永远不等于删除。
        !blocked && self.matches_value(self.actual(report).map(|i| &i.value))
    }
    pub fn matches_value(&self, actual: Option<&Value>) -> bool {
        scan::equivalent(actual, self.target.as_ref().map(|_| &self.item.value))
    }
    fn intermediate(&self, data: &Path, current: Option<&Row>) -> io::Result<bool> {
        if self.done {
            return Ok(false);
        }
        // 只有业务域持有的原始发布日志能证明一个尚未到后态的部分写入。
        if resources::is_kind(&self.item.kind) {
            return resources::resumable(data, &self.item);
        }
        if !installs::is_kind(&self.item.kind) {
            return Ok(false);
        }
        let recorded = self.before.witness.as_deref().and_then(database_part);
        let observed = current.and_then(|r| r.witness.as_deref()).and_then(database_part);
        // 原件可部分发布，但原始数据库那一半必须仍是所选见证；缺见证不授权重新登记。
        if recorded.is_none() || recorded != observed {
            return Ok(false);
        }
        installs::resumable(data, &self.item)
    }
    pub fn validate(&self, report: &Report, resuming: Option<&Path>) -> io::Result<()> {
        // validate 在首次应用与每次恢复中都执行；不因上次已写过某一步而跳过代次检查。
        let generation = self.trusted(report).map_or(0, |r| r.generation);
        if generation != self.before.generation {
            return Err(stale());
        }
        let row = report.rows.iter().find(|r| r.id == self.id);
        if !self.done && row.is_some_and(|r| self.before.matches(r)) {
            return Ok(());
        }
        // 首次应用遇到第三态立即停止。只有已经开始发布的计划才允许续作。
        let Some(data) = resuming else {
            return Err(stale());
        };
        if self.reached(report) || self.intermediate(data, row)? {
            return Ok(());
        }
        Err(stale())
    }
}
fn database_part(witness: &str) -> Option<&str> {
    witness.split_once(':').map(|(db, _)| db)
}
