//! 存储仅供展示的检查回执；读取时重挂时间和待办状态，不泄露现场指纹或恢复值。
use super::super::{
    fixed::{self, Store},
    plan,
    scan::{Report, save, state},
    sql,
};
use serde_json::{Value, json};
use std::{io, path::PathBuf};

fn envelope(store: Option<&Store>, value: &mut Value) -> io::Result<()> {
    let path = fixed::path().unwrap_or_else(|_| PathBuf::from("~/.SSMT4-Linux/Metadata"));
    value["directory"] = json!(path);
    // 旧回执可能在准备计划前生成；这里只刷新会话状态，不重新认可任何业务值。
    for field in ["startedAt", "closedAt", "interrupted", "clean", "sessionId"] {
        let stored = store.map(|s| state::<Value>(&s.db, field)).transpose()?.flatten();
        value[field] = stored.unwrap_or(Value::Null);
    }
    value["rebuiltAt"] = json!(store.map(|s| state::<u64>(&s.db, "rebuiltAt")).transpose()?.flatten());
    let pending = store.map(|s| plan::pending(&s.db)).transpose()?.unwrap_or(false);
    value["pending"] = json!(pending);
    Ok(())
}

pub(in crate::server::metadata) fn disabled(reason: &str) -> io::Result<Value> {
    // 恢复库无法安全打开时，受限页仍可显示原因，但此项没有任何操作权限。
    let mut value = json!({
        "reportId": "", "mode": "recovery",
        "items": [{"id": "repository", "kind": "metadata", "key": "index", "state": "unavailable",
                   "fields": [], "generation": 0, "actions": [], "reason": reason, "source": "trusted"}]
    });
    envelope(None, &mut value)?;
    Ok(value)
}

pub(in crate::server::metadata) fn publish(store: &mut Store, report: &Report) -> io::Result<Value> {
    let mode = if report.recovery() { "recovery" } else { "normal" };
    let mut value = json!({"reportId": report.id, "items": report.rows, "mode": mode});
    if let Some(preview) = &report.rebuild {
        value["rebuild"] = json!(preview);
    }
    envelope(Some(store), &mut value)?;
    // 更新的是最近检查结果，不切换可信头；备份候选不改活动项的结果。
    let tx = store.db.transaction().map_err(sql)?;
    {
        let sql_text = "UPDATE heads SET result=? WHERE kind=? AND key=? AND result!=?";
        let mut update = tx.prepare(sql_text).map_err(sql)?;
        for row in report.rows.iter().filter(|r| r.source == "trusted") {
            let _updated = update.execute(rusqlite::params![row.state, row.kind, row.key, row.state]).map_err(sql)?;
        }
    }
    // 行状态与展示回执一起落库，读者不会看到仅更新了一半的检查。
    save(&tx, "report", &value)?;
    let committed = tx.commit();
    committed.map_err(sql)?;
    Ok(value)
}

/// 返回现有报告而不是隐式复查；没有报告时由 CLI 选择如何采集现场。
pub(in crate::server::metadata) fn current(store: &Store) -> io::Result<Option<Value>> {
    let Some(mut value) = state(&store.db, "report")? else {
        return Ok(None);
    };
    envelope(Some(store), &mut value)?;
    Ok(Some(value))
}
