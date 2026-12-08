//! 安全修复只发布可重新核实的派生结果，不切换可信头、不执行恢复计划。
//! 预期结果经过单独读事务核对后才可作为成功回执展示。

use super::{Report, Store, display, plan, scan::Row, sql, stage_results, with_plan};
use crate::server::metadata::invalid;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use serde::Serialize;
use serde_json::Value;
use std::io;

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "camelCase")]
pub(in crate::server::metadata) enum Outcome {
    Repaired(Verified),
    NoChange(Verified),
    Pending,
    Protected,
    Unavailable { report: Value },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
// 展示值取自实际已提交的缓存，不能返回内存中未核对的候选报告。
pub(in crate::server::metadata) struct Verified {
    report_rebuilt: bool,
    head_results: usize,
    unverified_head_results: usize,
    report: Value,
}

fn cache(db: &Connection) -> io::Result<Option<Value>> {
    // 只有缓存正文允许降为缺失；读库错误仍必须阻止发布。
    let report = db.query_row("SELECT value FROM state WHERE name='report'", [], |row| {
        Ok(row.get_ref(0)?.as_str().ok().and_then(|text| serde_json::from_str(text).ok()))
    });
    Ok(report.optional().map_err(sql)?.flatten())
}

fn version(db: &Connection) -> io::Result<i64> {
    let revision = db.query_row("PRAGMA data_version", [], |row| row.get(0));
    revision.map_err(sql)
}

fn verifiable(row: &Row) -> bool {
    row.reason.is_none() && matches!(row.state.as_str(), "consistent" | "changed" | "added" | "missing")
}

pub(in crate::server::metadata) fn publish(store: &mut Store, snapshot: impl FnOnce(&Store) -> io::Result<Report>) -> io::Result<Outcome> {
    // 在读取任何现场结果前取版本，用来拒绝扫描期间其他连接成功提交的旧视图。
    let before = version(&store.db)?;
    if plan::progress(&store.db)?.is_some_and(|progress| progress.pending()) {
        return Ok(Outcome::Pending);
    }
    let cached = cache(&store.db)?;
    if protected(cached.as_ref()) {
        return Ok(Outcome::Protected);
    }
    let observed = snapshot(store)?;
    let expected = display(store, &observed)?;
    let report_rebuilt = cached.as_ref() != Some(&expected);
    let heads = trusted_heads(&observed);
    let repairable = heads.clone().filter(|row| verifiable(row));
    let unverified_head_results = heads.filter(|row| !verifiable(row)).count();
    let Some(head_results) = write_results((&mut store.db, before), repairable.clone(), report_rebuilt.then_some(&expected))? else {
        return Ok(Outcome::Pending);
    };
    let report = verified_report(&mut store.db, &expected, repairable)?;
    let report = with_plan(Some(store), report)?;
    let verified = Verified { report_rebuilt, head_results, unverified_head_results, report };
    Ok(if report_rebuilt || head_results > 0 { Outcome::Repaired(verified) } else { Outcome::NoChange(verified) })
}

fn protected(cached: Option<&Value>) -> bool {
    // 引导和计划故障不能通过扫描重现，不能把这份回执替成看起来正常的新报告。
    cached
        .and_then(|value| value["items"].as_array())
        .is_some_and(|items| items.iter().any(|row| matches!(row["kind"].as_str(), Some("bootstrap" | "recovery-plan"))))
}

fn trusted_heads(report: &Report) -> impl Iterator<Item = &Row> + Clone {
    // 无可信版本的观察仍可显示，但没有现存可信头可更新。
    report.rows.iter().filter(|row| row.source == "trusted" && row.generation > 0)
}

fn write_results<'a>(
    (db, before): (&mut Connection, i64),
    repairable: impl Iterator<Item = &'a Row>,
    report: Option<&Value>,
) -> io::Result<Option<usize>> {
    // 扫描时不占索引的写锁；业务写者提交后不能用旧扫描覆盖其检查结果。
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate).map_err(sql)?;
    if plan::pending(&tx)? {
        // 等待写权限期间也可能排入计划，不能只依赖扫描前的判断。
        return Ok(None);
    }
    if version(&tx)? != before {
        return Err(invalid("检查期间恢复索引已更新，请重试安全修复"));
    }
    let head_results = stage_results(&tx, repairable, report)?;
    let committed = tx.commit();
    committed.map_err(sql)?;
    Ok(Some(head_results))
}

fn verified_report<'a>(db: &mut Connection, expected: &Value, repairable: impl Iterator<Item = &'a Row>) -> io::Result<Value> {
    // 成功回执来自已提交的索引，而不是重新计算的预期值。
    let tx = db.transaction().map_err(sql)?;
    let report = cache(&tx)?.filter(|read| read == expected).ok_or_else(|| invalid("检查报告回读不一致"))?;
    {
        // 逐项按业务键回读，整个报告一致不代表检查头已同步。
        let mut read = tx.prepare("SELECT result IS ?1 FROM heads WHERE kind=?2 AND key=?3").map_err(sql)?;
        for row in repairable {
            let matches = read.query_row((&row.state, &row.kind, &row.key), |r| r.get::<_, bool>(0)).map_err(sql)?;
            if !matches {
                return Err(invalid("项目检查结果回读不一致"));
            }
        }
    }
    let committed = tx.commit();
    committed.map_err(sql)?;
    Ok(report)
}
