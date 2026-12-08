//! 父日志只描述一次选择及其派工授权。
//! 编号目录不是凭据，恢复时还要验证其身份与冻结计划。

use super::{
    Database, Slot, layout,
    manifest::{self, Choice, Plan},
    registry, task_record,
};
use crate::server::{download::object_identity, filesystem::storage_volume, task_cache};
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use std::{fs::File, io, path::Path, sync::Arc, time::Instant};

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    pub id: i64,
    pub game_id: String,
    pub folder: String,
    pub revision: String,
    pub selection: Choice,
    pub phase: String,
    // 目录改名或替换后，即使复用同一任务编号也不能取得原记录的权限。
    pub directory: [u8; 16],
    pub plan_sha256: Option<String>,
    pub first_transfer: Option<i64>,
    pub transfer_count: usize,
    // 旧父日志省略此标志，恢复时仍按连续整数寻址已经落盘的成员。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub snowflake_transfers: bool,
    pub total: Option<u64>,
    pub received: u64,
    pub attempt: Option<String>,
    pub error: Option<String>,
    pub settled: bool,
}

pub(super) fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "游戏父任务身份、阶段或冻结凭据不符")
}

impl Record {
    // 工人只能为原选择冻结计划；
    // 日志损坏不能以新取得的来源修复。
    pub fn check_plan(&self, plan: &Plan) -> io::Result<()> {
        let c = &self.selection;
        if self.game_id != plan.game_id
            || self.folder != plan.folder
            || self.revision != plan.revision
            || c.channel != plan.channel
            || c.quality != plan.quality
            || c.version != plan.version
        {
            return Err(invalid());
        }
        if self.plan_sha256.is_some() && (self.total != Some(plan.total_size) || self.transfer_count != plan.assets.len()) {
            return Err(invalid());
        }
        Ok(())
    }

    // 零字节的成员仍需独立编号；区间长度为零仅表示还没有冻结。
    fn check_range(&self) -> bool {
        match (&self.plan_sha256, self.first_transfer, self.total) {
            (None, None, None) => self.transfer_count == 0 && self.received == 0 && !self.snowflake_transfers,
            (Some(sha), Some(first), Some(total)) => {
                manifest::hex(sha, 64)
                    && first > self.id
                    && self.received <= total
                    && task_cache::range_end(first, self.transfer_count, self.snowflake_transfers).is_ok()
            }
            _ => false,
        }
    }

    // paused 可有持久网络原因，也可由用户发起而没有错误；
    // 其它进行中阶段不能沿用它。
    fn error_matches_phase(&self) -> bool {
        match self.phase.as_str() {
            "failed" => self.error.is_some(),
            "paused" => true,
            _ => self.error.is_none(),
        }
    }

    // 记录精确选项，并限制两类现存指针：摘要只能指冻结计划，令牌只能指本次向导。
    pub fn validate(&self, id: i64) -> io::Result<()> {
        let c = &self.selection;
        layout::check_folder(&self.folder)?;
        manifest::labels(&c.channel, &c.quality, &c.version)?;
        if self.id != id || !manifest::valid_id(&self.game_id) || !manifest::hex(&self.revision, 64) || !self.check_range() {
            return Err(invalid());
        }
        if !self.error_matches_phase() {
            return Err(invalid());
        }
        if self.attempt.as_deref().is_some_and(|s| !manifest::hex(s, 32)) {
            return Err(invalid());
        }
        self.check_phase()
    }

    fn check_phase(&self) -> io::Result<()> {
        // 成功与终态历史都已经提交才可释放活动槽；
        // 中间状态不接受 settled 标记。
        let terminal = matches!(self.phase.as_str(), "failed" | "cancelled" | "complete");
        if self.settled && !terminal {
            return Err(invalid());
        }
        let frozen = self.plan_sha256.is_some();
        match self.phase.as_str() {
            "queued" | "paused" | "pausing" | "cancelling" | "cancelled" | "failed" => Ok(()),
            "resolving" if !frozen => Ok(()),
            "running_installer" if frozen && self.attempt.is_some() => Ok(()),
            "downloading" | "verifying" | "extracting" | "awaiting_installer" | "publishing" | "complete" if frozen => Ok(()),
            _ => Err(invalid()),
        }
    }

    pub fn sha(&self) -> io::Result<&str> {
        self.plan_sha256.as_deref().ok_or_else(invalid)
    }

    // 结算与重放使用同一条历史证明。清空可见历史不会使终态凭据失效。
    pub(super) fn matches_history(&self, db: &Connection) -> io::Result<bool> {
        let sql = "SELECT EXISTS(SELECT 1 FROM install_history WHERE kind='game' AND job_id=?1 AND release_id=?2
            AND display_name=?3 AND phase=?4 AND total_bytes IS ?5 AND error IS ?6)";
        let total = self.total.map(i64::try_from).transpose().map_err(io::Error::other)?;
        let found =
            db.query_row(sql, params![self.id, self.game_id, self.folder, self.phase, total, self.error], |row| row.get::<_, bool>(0));
        found.map_err(io::Error::other)
    }

    // 只在写者已经排空后调用；
    // 成功必须由部署器在登记事务内提交。
    pub fn record_stop(&self) -> io::Result<()> {
        let total = self.total.map(i64::try_from).transpose().map_err(io::Error::other)?;
        registry::terminal((self.id, &self.game_id, &self.folder), &self.phase, (total, self.error.as_deref()))
    }
}

impl Slot {
    pub(super) fn new(dir: File, record: Record) -> Self {
        Self {
            received: record.received,
            rate: 0,
            disk_rate: 0,
            due: Instant::now(),
            busy: false,
            last_sample: Default::default(),
            progress: None,
            problem: None,
            record: Arc::new(record),
            dir: Arc::new(dir),
        }
    }

    // 重开名称用于比对，所有写入仍只通过最初固定的目录描述符。
    pub(super) fn attached(&self, root: &Path) -> io::Result<()> {
        let r = &self.record;
        let (_, current) = task_cache::open_task(root, r.id)?;
        let held = object_identity(&self.dir)?;
        if object_identity(&current)? != held || (held != r.directory && !storage_volume::matches_packed(&self.dir, r.directory)?) {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn restore_sample(&mut self, db: &Database) -> io::Result<()> {
        use rusqlite::OptionalExtension;
        let conn = db.read_connection().map_err(io::Error::other)?;
        let last: Option<(String, Option<i64>, Option<String>)> = conn
            .query_row(
                "SELECT phase,received,progress FROM task_stages WHERE job_id=?1 ORDER BY sequence DESC LIMIT 1",
                [self.record.id],
                |r| r.try_into(),
            )
            .optional()
            .map_err(io::Error::other)?;
        // 阶段已切换时仍然信任父日志；
        // 历史样本不能把工人退回上一步。
        let Some((_, amount, detail)) = last.filter(|(phase, ..)| phase == &self.record.phase) else {
            return Ok(());
        };
        self.received = amount.map(u64::try_from).transpose().map_err(io::Error::other)?.unwrap_or(self.received);
        self.progress = detail.as_deref().map(serde_json::from_str).transpose()?;
        Ok(())
    }

    pub(super) fn sample(&self, db: &Database, force: bool) -> io::Result<()> {
        // 逐介质回调可能每秒数千次。
        // 先在持槽锁内限频，阶段边界始终落盘。
        let last = self.last_sample.get();
        if !force && last.is_some_and(|t| t.elapsed().as_secs() == 0) {
            return Ok(());
        }
        let progress = self.progress.map(serde_json::to_value).transpose()?;
        let frame = crate::server::task_progress::Frame {
            phase: &self.record.phase,
            stage: "",
            received: Some(self.received),
            total: self.record.total,
            progress,
            error: self.record.error.as_deref(),
        };
        frame.save(db, self.record.id, true)?;
        self.last_sample.set(Some(Instant::now()));
        Ok(())
    }

    pub(super) fn persist(&mut self, (root, db): (&Path, &Database), update: impl FnOnce(&mut Record)) -> io::Result<()> {
        self.attached(root)?;
        // 保留原快照直到同步写入成功；
        // 磁盘满时内存状态不能抢先越过交接屏障。
        let mut next = (*self.record).clone();
        next.received = self.received;
        update(&mut next);
        next.validate(self.record.id)?;
        let conn = db.read_connection().map_err(io::Error::other)?;
        task_record::save(conn, (next.id, &self.dir), &next)?;
        crate::logging::business::phase(
            "game_install",
            (next.id, Some(&next.game_id)),
            (&self.record.phase, &next.phase, next.error.as_deref()),
        );
        self.received = next.received;
        if self.record.phase != next.phase {
            (self.rate, self.disk_rate) = (0, 0);
        }
        // 接下来的快照以已同步的进度为准，
        // 不显示之前失效的瞬时错误。
        (self.problem, self.progress) = (None, None);
        // 成功的通知随后在锁外回收后发送；失败与取消不经过那条路径。
        if next.settled && !self.record.settled && next.phase != "complete" {
            crate::server::cache_management::settled(crate::server::cache_management::Source::GameInstall);
        }
        self.record = Arc::new(next);
        self.due = Instant::now();
        self.sample(db, true)
    }
}
