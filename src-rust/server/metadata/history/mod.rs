//! 只归档已结回执；绝不把归档写回会触发结算的业务表。
//! 原表仍是运行态权威：清空只改变可见性，不能删除既有回执或复活断点。
mod page;
use super::{Delta, Item, Snapshot, finish_batch, initialized, invalid, prepare_batch, sql, unprotected};
use crate::server::database::{Database, first_column};
pub(super) use page::display;
use rusqlite::{Connection, OptionalExtension, Row, types::ValueRef};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::Path};

pub(crate) const DOWNLOAD: &str = "download-history";
const CLEAR: &str = "download-history-state";
const MAINTENANCE: &str = "maintenance-history";
const CLEAR_KEY: &str = "visibility";
// 归档格式把 SQLite 有符号 64 位任务号、次序和世代号写成十进制字符串。
// Web 页面直接显示字符串，绝不经 JavaScript 的安全整数范围转换。

pub(super) fn is_kind(kind: &str) -> bool {
    matches!(kind, DOWNLOAD | CLEAR | MAINTENANCE)
}

fn terminal(phase: &str) -> bool {
    matches!(phase, "complete" | "cancelled" | "failed")
}

fn subject_kind(kind: &str) -> bool {
    matches!(kind, "proton" | "dxvk" | "vkd3d" | "game" | "migoto" | "remote_mod" | "launcher_installer")
}

// 自由文本不进入历史对象；只有可在界面按代码翻译的阶段名会被保留。
fn code(value: &str) -> bool {
    value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-'))
}

fn identity(value: &str) -> Option<&str> {
    // 标识可以包含冒号（远程 Mod），但不能是 URL、命令行或其他寻址指令。
    (!value.is_empty() && value.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':' | b'+')))
        .then_some(value)
}

// 阶段查询只读一个任务，并把私有错误正文投影为布尔值。
struct Stage {
    sequence: i64,
    phase: String,
    name: String,
    started: i64,
    updated: i64,
    received: Option<i64>,
    total: Option<i64>,
    has_error: bool,
}

impl Stage {
    fn from_row(r: &Row<'_>) -> rusqlite::Result<Self> {
        let (sequence, phase, name, started, updated, received, total, has_error) = r.try_into()?;
        Ok(Self { sequence, phase, name, started, updated, received, total, has_error })
    }

    fn value(&self, row: &Row<'_>) -> io::Result<Value> {
        if !self.valid() {
            return Err(invalid("任务阶段回执无效"));
        }
        // 末列保留 SQLite 的动态类型；非文本或 NULL 外的类型不能默认为“无进度”。
        let progress = stage_progress(row.get_ref(8).map_err(sql)?)?;
        Ok(json!({"sequence":self.sequence.to_string(),"phase":self.phase,"stage":self.name,
            "startedMs":self.started,"updatedMs":self.updated,"received":self.received,"total":self.total,
            "hasError":self.has_error,"progress":progress}))
    }

    fn valid(&self) -> bool {
        self.sequence > 0
            && !self.phase.is_empty()
            && code(&self.phase)
            && code(&self.name)
            && [Some(self.started), Some(self.updated), self.received, self.total].into_iter().flatten().all(|n| n >= 0)
    }
}

/// 历史只需要最终计量；新增进度字段不会自动成为永久保存的用户数据。
fn stage_progress(raw: ValueRef<'_>) -> io::Result<Value> {
    match raw {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Text(raw) => progress_value(serde_json::from_slice(raw).map_err(|_| invalid("阶段计量无法解析"))?),
        _ => Err(invalid("阶段计量类型无效")),
    }
}

fn progress_value(mut value: Value) -> io::Result<Value> {
    // 旧库的 SQL NULL 与显式的 JSON null 都表示没有最终计量。
    if value.is_null() {
        return Ok(value);
    }
    let fields = value.as_object_mut().ok_or_else(|| invalid("阶段计量结构无效"))?;
    // 白名单不包括实时速率、请求信息或非公开扩展字段。
    const COUNTERS: &[&str] = &["entries", "totalEntries", "bytes", "totalBytes", "writtenBytes", "elapsedMs"];
    fields.retain(|k, _| COUNTERS.contains(&k.as_str()));
    if fields.values().any(|v| !v.is_null() && !v.is_u64()) {
        return Err(invalid("阶段计量字段无效"));
    }
    // 没有公开计数时不建立空计量对象，保证各世代的规范化结果一致。
    if fields.is_empty() {
        return Ok(Value::Null);
    }
    Ok(value)
}

// 按同一快照读任务与失败前驱。LEFT JOIN 的空值区分没有前驱与引用了已丢失的任务。
type DownloadRow = (String, String, String, Option<i64>, bool, bool, Option<i64>, Option<String>, Option<String>, Option<String>);

// 只有终态才入档。重试须指向更早且同组件同发布的失败回执。
pub(crate) fn capture_key(db: &Connection, job: i64) -> io::Result<Option<Value>> {
    const DOWNLOAD_ROW: &str = "SELECT h.kind,h.release_id,h.phase,h.total_bytes,h.error IS NOT NULL,
        NOT EXISTS(SELECT 1 FROM visible_install_history v WHERE v.job_id=h.job_id),r.failed_job,p.kind,p.release_id,p.phase
        FROM install_history h LEFT JOIN component_job_retries r ON r.retry_job=h.job_id
        LEFT JOIN install_history p ON p.job_id=r.failed_job WHERE h.job_id=?1";
    let mut query = db.prepare(DOWNLOAD_ROW).map_err(sql)?;
    let result: Option<DownloadRow> = query.query_row([job], |row| row.try_into()).optional().map_err(sql)?;
    let Some((kind, subject, phase, size, has_error, hidden, retry_of, old_kind, old_subject, old_phase)) = result else {
        return Ok(None);
    };
    if job <= 0 || !subject_kind(&kind) || subject.is_empty() || !terminal(&phase) || size.is_some_and(|n| n < 0) {
        return Err(invalid("下载终态无效"));
    }
    let parent = (old_kind.as_deref(), old_subject.as_deref(), old_phase.as_deref());
    if retry_of.is_some_and(|from| {
        from <= 0
            || from >= job
            || !matches!(kind.as_str(), "proton" | "dxvk" | "vkd3d")
            || parent != (Some(kind.as_str()), Some(subject.as_str()), Some("failed"))
    }) {
        return Err(invalid("下载重试关系无效"));
    }
    let (stages, settled) = settled_stages(db, job, &phase)?;
    Ok(Some(json!({"formatVersion":1,"jobId":job.to_string(),"subjectKind":kind,"subjectId":identity(&subject),
        "status":phase,"hidden":hidden,"totalBytes":size,"hasError":has_error,
        "retryOf":retry_of.map(|id|id.to_string()),"updatedMs":settled,"stages":stages})))
}

// 结算触发器封存阶段；阶段必须与终态相符，也不能在终态后接收记录。
fn settled_stages(db: &Connection, job: i64, phase: &str) -> io::Result<(Vec<Value>, Option<i64>)> {
    const STAGES: &str = "SELECT sequence,phase,stage,started_ms,updated_ms,received,total,error IS NOT NULL,progress
        FROM task_stages WHERE job_id=?1 ORDER BY sequence";
    let mut query = db.prepare(STAGES).map_err(sql)?;
    let mut stages = Vec::new();
    let mut settled = None;
    let mut history = query.query([job]).map_err(sql)?;
    while let Some(row) = history.next().map_err(sql)? {
        let stage = Stage::from_row(row).map_err(sql)?;
        let terminal = terminal(&stage.phase);
        // 结算之后再出现任何阶段，哪怕它也是同一个终态，整条回执也不可信。
        if settled.is_some() || (terminal && stage.phase != phase) {
            return Err(invalid("下载阶段与终态回执不符"));
        }
        if terminal {
            settled = Some(stage.updated);
        }
        stages.push(stage.value(row)?);
    }
    // V10 之前的回执可能没有任何阶段；不要补造时钟或进度。
    if !stages.is_empty() && settled.is_none() {
        return Err(invalid("下载终态缺少结算阶段"));
    }
    Ok((stages, settled))
}

// 只读取业务回执的必要字段，不携带日志内容或进行中维护。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MaintenanceRecord {
    job_id: String,
    action: String,
    phase: String,
    processed_files: u64,
    verified_files: Option<u64>,
    error: Option<String>,
}

fn maintenance_key(db: &Connection, run: i64) -> io::Result<Option<Value>> {
    let mut query = db.prepare("SELECT game,job_id,report,updated_ms FROM game_maintenance_runs WHERE run_id=?1").map_err(sql)?;
    let Some((game, job, report, time)) = query
        .query_row([run], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?)))
        .optional()
        .map_err(sql)?
    else {
        return Ok(None);
    };
    let report: MaintenanceRecord = serde_json::from_str(&report).map_err(|_| invalid("维护回执无法解析"))?;
    if !valid_run((run, job, time), &game, &report) {
        return Err(invalid("维护回执身份或类型无效"));
    }
    match report.phase.as_str() {
        "running" => return Ok(None),
        "complete" | "failed" | "interrupted" => (),
        _ => return Err(invalid("维护回执阶段未知")),
    }
    Ok(Some(json!({"formatVersion":1,"runId":run.to_string(),"jobId":job.to_string(),"subjectId":identity(&game),
        "status":report.phase,"updatedMs":time,"action":report.action,"processedFiles":report.processed_files,
        "verifiedFiles":report.verified_files,"hasError":report.error.is_some()})))
}

fn valid_run((run, job, time): (i64, i64, i64), game: &str, record: &MaintenanceRecord) -> bool {
    // 任务号来自两种独立载体，必须相同；旧 JSON 未声明的动作不能在 UI 显示为成功。
    let action_known = matches!(record.action.as_str(), "verify" | "uninstall" | "apply" | "restore");
    [run, job].into_iter().all(|id| id > 0) && time >= 0 && !game.is_empty() && record.job_id.parse::<i64>() == Ok(job) && action_known
}

// 世代与同次清空修改的全部键一起推进；重启不会重新显示已清空任务。
fn clear_state(db: &Connection) -> io::Result<Option<Value>> {
    let revision = db.query_row("SELECT revision FROM download_history_state WHERE singleton=1", [], first_column::<i64>).map_err(sql)?;
    // 只读可见性世代，不去读取或重放未完成下载的断点。
    if revision < 0 {
        return Err(invalid("下载历史清空世代无效"));
    }
    Ok(Some(json!({"formatVersion":1,"revision":revision.to_string()})))
}

// 同一个 i64 可同时属于下载与维护，键必须连同来源域解释。
#[derive(Clone, Copy)]
pub(crate) enum Key {
    Job(i64),
    Clear,
    Maintenance(i64),
}

impl Key {
    fn kind(self) -> &'static str {
        match self {
            Self::Job(_) => DOWNLOAD,
            Self::Clear => CLEAR,
            Self::Maintenance(_) => MAINTENANCE,
        }
    }

    fn key(self) -> String {
        match self {
            Self::Job(id) | Self::Maintenance(id) => id.to_string(),
            Self::Clear => CLEAR_KEY.into(),
        }
    }

    fn value(self, db: &Connection) -> io::Result<Option<Value>> {
        match self {
            Self::Job(id) => capture_key(db, id),
            Self::Clear => clear_state(db),
            Self::Maintenance(id) => maintenance_key(db, id),
        }
    }
}

// 只枚举标识，随后逐条读取：一条损坏的正文不应隐藏同表中其他有效任务。
fn each_id(db: &Connection, query: &str, mut visit: impl FnMut(i64) -> io::Result<()>) -> io::Result<()> {
    let mut statement = db.prepare(query).map_err(sql)?;
    for id in statement.query_map([], first_column::<i64>).map_err(sql)? {
        visit(id.map_err(sql)?)?;
    }
    Ok(())
}

impl Snapshot {
    fn history(&mut self, db: &Connection, key: Key) {
        match key.value(db) {
            Ok(Some(value)) => self.items.push(Item { kind: key.kind().into(), key: key.key(), value }),
            Ok(None) => (),
            Err(error) => self.issues.push((key.kind().into(), key.key(), error.to_string())),
        }
    }

    fn history_source(&mut self, db: &Connection, query: &str, key: fn(i64) -> Key) {
        let result = each_id(db, query, |id| {
            self.history(db, key(id));
            Ok(())
        });
        // 无法枚举表的来源错误与单条回执错误分开报告，不把未读记录误作已删除。
        if result.is_err() {
            self.issues.push((key(0).kind().into(), "*".into(), "无法读取归档来源索引".into()));
        }
    }
}

pub(super) fn capture_db(_data: &Path, db: &Connection, snapshot: &mut Snapshot) -> io::Result<()> {
    snapshot.history(db, Key::Clear);
    snapshot.history_source(db, "SELECT job_id FROM install_history ORDER BY job_id", Key::Job);
    snapshot.history_source(db, "SELECT run_id FROM game_maintenance_runs ORDER BY run_id", Key::Maintenance);
    if db.query_row("SELECT EXISTS(SELECT 1 FROM game_maintenance_runs WHERE CASE WHEN json_valid(report) THEN json_extract(report,'$.phase') END='running')",
        [], first_column::<bool>).map_err(sql)? {
        snapshot.issues.push(("runtime".into(),"maintenance".into(),"进行中的维护依赖原现场，不会从历史重放".into()));
    }
    Ok(())
}

struct Entry {
    scope: Key,
    key: String,
    before: Option<Value>,
}

/// 在原写事务中采集受影响的键；不为正在运行的采样或无关历史创建凭据。
pub(crate) struct Changes(Vec<Entry>);
/// 源事务已产生终态但未必完成持久化，只有提交后的真实读数才能确认此凭据。
pub(crate) struct Pending(Option<String>, Vec<Entry>);

// 这些入口均由源业务的写者持事务调用，不在事后扫描时推测哪些行属于一次操作。
impl Changes {
    fn track_key(&mut self, db: &Connection, scope: Key) -> io::Result<()> {
        // 记录的是触发器运行前的值，不在 Metadata 写锁内访问主库。
        self.0.push(Entry { scope, key: scope.key(), before: scope.value(db)? });
        Ok(())
    }

    pub(crate) fn track(db: &Connection, key: Key) -> io::Result<Self> {
        let mut change = Self(Vec::new());
        if initialized()? {
            change.track_key(db, key)?;
        }
        Ok(change)
    }

    // 清空同时隐藏当前可见的下载；先捕获这些行，不能把原本就隐藏的旧行归入本次修改。
    pub(crate) fn clearing(db: &Connection) -> io::Result<Self> {
        let mut change = Self(Vec::new());
        if initialized()? {
            change.track_key(db, Key::Clear)?;
            each_id(db, "SELECT job_id FROM visible_install_history ORDER BY job_id", |id| change.track_key(db, Key::Job(id)))?;
        }
        Ok(change)
    }

    // 只追踪上一次真的处于维护中的条目，不能以本次启动为由给所有历史重签。
    pub(crate) fn interrupted(db: &Connection) -> io::Result<Self> {
        let mut change = Self(Vec::new());
        if initialized()? {
            each_id(db, "SELECT run_id FROM game_maintenance_runs WHERE json_extract(report,'$.phase')='running' ORDER BY run_id", |id| {
                change.track_key(db, Key::Maintenance(id))
            })?;
        }
        Ok(change)
    }

    // 触发器已运行但源事务尚未提交；先记录前后摘要。
    pub(crate) fn prepare_commit(mut self, db: &Connection) -> io::Result<Pending> {
        if self.0.is_empty() {
            return Ok(Pending(None, Vec::new()));
        }
        let after = self.0.iter().map(|e| e.scope.value(db)).collect::<io::Result<Vec<_>>>()?;
        let deltas = self
            .0
            .iter()
            .zip(&after)
            .map(|(e, value)| Delta { kind: e.scope.kind(), key: &e.key, before: e.before.as_ref(), after: value.as_ref() })
            .collect::<Vec<_>>();
        let change = prepare_batch(&deltas)?;
        // 向固定库提交后不再需要原正文，等待源事务结束期间只保留回读所需的键。
        for entry in &mut self.0 {
            entry.before = None;
        }
        Ok(Pending(change, self.0))
    }
}

impl Pending {
    // 源提交后用一致读事务回读批次；释放读事务再确认 Metadata 头。
    // 回读失败不重跑清空或结算，向调用方报告「已保存但未受保护」。
    pub(crate) fn finish(self, db: &Database) -> io::Result<()> {
        if self.0.is_none() {
            return Ok(());
        }
        let db = db.read_connection().map_err(io::Error::other).map_err(unprotected)?;
        let tx = db.unchecked_transaction().map_err(sql).map_err(unprotected)?;
        let values = readback(tx, &self.1).map_err(unprotected)?;
        // 回读逐项对应同次 prepare_commit 的键，不允许触发器顺带认可无关行。
        let actual = self.1.iter().zip(&values).map(|(e, v)| (e.scope.kind(), e.key.as_str(), v.as_ref())).collect::<Vec<_>>();
        finish_batch(self.0, &actual)
    }
}

// 连接上的一致读事务必须在写固定索引之前释放，不跨越两套库的锁。
fn readback(tx: rusqlite::Transaction<'_>, entries: &[Entry]) -> io::Result<Vec<Option<Value>>> {
    let values = entries.iter().map(|e| e.scope.value(&tx)).collect::<io::Result<_>>()?;
    let committed = tx.commit();
    committed.map(|()| values).map_err(sql)
}
