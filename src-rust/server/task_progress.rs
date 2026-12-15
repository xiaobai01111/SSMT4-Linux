//! 阶段记录只用于显示与诊断。
//! 下载、解包及向导仍按各自的持久交接凭据恢复。
use super::database::Database;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::io;

#[derive(Default)]
pub(crate) struct Frame<'a> {
    pub phase: &'a str,
    pub stage: &'a str,
    pub received: Option<u64>,
    pub total: Option<u64>,
    pub progress: Option<serde_json::Value>,
    pub error: Option<&'a str>,
}

// SQLite 的安装字节数为有符号整数；
// 越界输入不能截断成负进度。
fn integer(value: Option<u64>) -> rusqlite::Result<Option<i64>> {
    value.map(i64::try_from).transpose().map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))
}

// 新阶段与原阶段采样共享字节数约束，但不能交换各自的 SQL 原子条件。
enum Sample {
    Insert(i64),
    Update { sequence: i64, now: i64 },
}

impl Frame<'_> {
    // 子阶段由安装器随进度上报，旧记录只提供外层阶段名。
    fn stage_name(&self) -> &str {
        self.progress.as_ref().and_then(|p| p["stage"].as_str()).unwrap_or(self.stage)
    }

    // 文件采样沿用详情接口的阶段与字节类型。相邻同阶段只保留首个时间与最后一帧。
    pub(super) fn summarize(self, stages: &mut Vec<Stage>, now: i64) -> io::Result<()> {
        let received = integer(self.received).map_err(io::Error::other)?;
        let total = integer(self.total).map_err(io::Error::other)?;
        let mut next = Stage {
            phase: self.phase.into(),
            stage: self.stage_name().into(),
            started_ms: now,
            updated_ms: now,
            received,
            total,
            progress: self.progress,
            error: self.error.map(str::to_owned),
        };
        if let Some(last) = stages.last_mut()
            && last.phase == next.phase
            && last.stage == next.stage
        {
            next.started_ms = last.started_ms;
            *last = next;
        } else {
            stages.push(next);
        }
        Ok(())
    }

    pub fn save(&self, db: &Database, id: i64, force: bool) -> io::Result<()> {
        let conn = db.read_connection().map_err(io::Error::other)?;
        if matches!(self.phase, "complete" | "failed" | "cancelled") {
            return Ok(());
        }
        self.sample(conn, id, force).map_err(io::Error::other)
    }

    pub(crate) fn sample(&self, conn: &Connection, id: i64, force: bool) -> rusqlite::Result<()> {
        // 已结算阶段由回执事务写入。
        // 迟到的后台采样不能重新打开任务。
        let previous = conn
            .query_row(
                "SELECT sequence,phase,stage,updated_ms,CAST(unixepoch('subsec')*1000 AS INTEGER)
            FROM task_stages WHERE job_id=?1 ORDER BY sequence DESC LIMIT 1",
                [id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, i64>(3)?, r.get::<_, i64>(4)?)),
            )
            .optional()?;
        let Some((sequence, phase, stage, last, now)) = previous else {
            return self.write_sample(conn, Sample::Insert(id));
        };
        if matches!(phase.as_str(), "complete" | "cancelled" | "failed") {
            return Ok(());
        }
        if (phase.as_str(), stage.as_str()) != (self.phase, self.stage_name()) {
            return self.write_sample(conn, Sample::Insert(id));
        }
        // 当系统时钟回拨时强制接纳新样本，不等待时钟追上旧时间戳。
        if force || now < last || now - last >= 1000 {
            return self.write_sample(conn, Sample::Update { sequence, now });
        }
        Ok(())
    }

    fn write_sample(&self, conn: &Connection, sample: Sample) -> rusqlite::Result<()> {
        let detail = self.progress.as_ref().map(ToString::to_string);
        let received = integer(self.received)?;
        let total = integer(self.total)?;
        // 如果终态刚提交，两条语句都允许影响零行；判断与写入不能拆开。
        let changed = match sample {
            // 新阶段用数据库时钟；没有字节读数时继承任务最近一次采样。
            Sample::Insert(id) => conn.execute(
                "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total,progress,error)
                 SELECT ?1,?2,?3,now,now,coalesce(?4,(SELECT received FROM task_stages WHERE job_id=?1 ORDER BY sequence DESC LIMIT 1)),
                        ?5,?6,?7 FROM (SELECT CAST(unixepoch('subsec')*1000 AS INTEGER) AS now)
                 WHERE NOT EXISTS(SELECT 1 FROM install_history WHERE job_id=?1)",
                params![id, self.phase, self.stage_name(), received, total, detail, self.error],
            ),
            // 阶段内纯通知没有读数时，保留该阶段此前的采样。
            Sample::Update { sequence, now } => conn.execute(
                "UPDATE task_stages SET updated_ms=?2,received=coalesce(?3,received),
                 total=coalesce(?4,total),progress=coalesce(?5,progress),error=?6 WHERE sequence=?1
                 AND NOT EXISTS(SELECT 1 FROM install_history WHERE job_id=task_stages.job_id)",
                params![sequence, now, received, total, detail, self.error],
            ),
        };
        changed.map(drop)
    }
}

// 历史接口返回同一任务的所有阶段；
// 列表仍然只读取当前动态进度。
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Stage {
    pub(super) phase: String,
    pub(super) stage: String,
    started_ms: i64,
    updated_ms: i64,
    pub received: Option<i64>,
    pub(super) total: Option<i64>,
    pub(super) progress: Option<serde_json::Value>,
    error: Option<String>,
}

impl Stage {
    pub(super) fn terminal(&self) -> bool {
        matches!(self.phase.as_str(), "complete" | "cancelled" | "failed")
    }

    // 升级时可能从 SQLite 中的最后一个阶段直接开始文件采样。
    // 只比较交接处相邻的两段，保留继续后再次发生的暂停。
    fn same_step(&self, previous: (&str, &str)) -> bool {
        (self.phase.as_str(), self.stage.as_str()) == previous
    }

    pub(super) fn omit_diagnostic(&mut self) -> bool {
        self.error.take().is_some()
    }
}

pub(super) fn append_active(history: &mut Vec<Stage>, active: &[Stage]) {
    if let (Some(last), Some(first)) = (history.last(), active.first())
        && first.same_step((&last.phase, &last.stage))
    {
        // 详情展示当前帧，原库中的历史样本仍原样保留。
        history.pop();
    }
    history.extend_from_slice(active);
}

// 仅在结算事务内调用。旧版本已写入的阶段保持原顺序，已提交的回执禁止重放摘要。
pub(super) fn archive(conn: &Connection, id: i64, stages: &[Stage]) -> rusqlite::Result<()> {
    let previous: Option<(String, String)> = conn
        .query_row("SELECT phase,stage FROM task_stages WHERE job_id=?1 ORDER BY sequence DESC LIMIT 1", [id], |row| row.try_into())
        .optional()?;
    // 结算不更新旧样本，只追加尚未入库的阶段。
    let stages = match (previous, stages.split_first()) {
        (Some((phase, stage)), Some((first, rest))) if first.same_step((&phase, &stage)) => rest,
        _ => stages,
    };
    let mut append = conn.prepare(
        "INSERT INTO task_stages(job_id,phase,stage,started_ms,updated_ms,received,total,progress,error)
         SELECT ?1,?2,?3,?4,?5,?6,?7,?8,?9 WHERE NOT EXISTS(SELECT 1 FROM install_history WHERE job_id=?1)",
    )?;
    for s in stages {
        let detail = s.progress.as_ref().map(ToString::to_string);
        append.execute(params![id, s.phase, s.stage, s.started_ms, s.updated_ms, s.received, s.total, detail, s.error])?;
    }
    Ok(())
}

type StoredStage = (String, String, i64, i64, Option<i64>, Option<i64>, Option<String>, Option<String>);

pub(crate) fn history(db: &Database, id: i64) -> io::Result<Vec<Stage>> {
    let conn = db.read_connection().map_err(io::Error::other)?;
    // 按持久序号读取，系统时钟回拨不会交换两个业务阶段。
    let sql = "SELECT phase,stage,started_ms,updated_ms,received,total,progress,error
        FROM task_stages WHERE job_id=?1 ORDER BY sequence";
    let mut stmt = conn.prepare(sql).map_err(io::Error::other)?;
    let rows = stmt
        .query_map([id], |r| {
            let (phase, stage, started_ms, updated_ms, received, total, data, error): StoredStage = r.try_into()?;
            // 帧内计数留在 JSON 中，以便老安装器读取以后的扩展字段。
            let progress = data
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|e| rusqlite::Error::FromSqlConversionFailure(6, rusqlite::types::Type::Text, Box::new(e)))?;
            Ok(Stage { phase, stage, started_ms, updated_ms, received, total, progress, error })
        })
        .map_err(io::Error::other)?;
    rows.collect::<rusqlite::Result<_>>().map_err(io::Error::other)
}
