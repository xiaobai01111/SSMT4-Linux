//! 页面摘要不是还原载荷。只公布已知字段，不能带出命令、私有错误正文或访问地址。
use super::{CLEAR, CLEAR_KEY, DOWNLOAD, MAINTENANCE, identity, invalid, subject_kind, terminal};
use serde_json::{Value, json};
use std::io;
// 页面仅收到投影白名单，不透传原回执或其中任意扩展字段。
pub(in crate::server::metadata) fn display(kind: &str, key: &str, value: Option<&Value>) -> io::Result<Value> {
    let mut row = json!({"kind":kind,"key":key,"status":"deleted","hidden":true});
    let Some(value) = value else {
        return deleted_row(row, key, kind);
    };
    if value["formatVersion"].as_u64() != Some(1) {
        return Err(invalid("未知历史归档版本"));
    }
    match kind {
        DOWNLOAD => download_row(&mut row, key, value)?,
        MAINTENANCE => maintenance_row(&mut row, key, value)?,
        CLEAR if key == CLEAR_KEY => visibility_row(&mut row, value)?,
        _ => return Err(invalid("历史归档内容与类别不符")),
    }
    summary(&mut row, value);
    Ok(row)
}

// 旧版本的回执可能没有结算时刻或可公开的发布 ID，不为展示填入当前时间或外部路径。
fn summary(row: &mut Value, value: &Value) {
    if let Some(time) = value["updatedMs"].as_i64().filter(|n| *n >= 0) {
        row["updatedMs"] = json!(time);
    }
    if let Some(id) = value["subjectId"].as_str().filter(|id| id.len() <= 160 && identity(id).is_some()) {
        row["subjectId"] = json!(id);
    }
}

// 删除世代也参与时间线，但不存在可以回填的源值。
fn deleted_row(mut row: Value, key: &str, kind: &str) -> io::Result<Value> {
    match kind {
        DOWNLOAD => row["jobId"] = json!(key),
        MAINTENANCE => row["runId"] = json!(key),
        CLEAR => (),
        _ => return Err(invalid("未知历史类别")),
    }
    Ok(row)
}

// 不把 64 位身份转换成网页 number；通过正整数校验后仍返回原字符串。
fn positive_id(value: &Value) -> Option<&str> {
    value.as_str().filter(|s| s.parse::<i64>().is_ok_and(|n| n > 0))
}

fn download_row(row: &mut Value, key: &str, value: &Value) -> io::Result<()> {
    // 任务键和载荷必须相互佐证，不让类型未知的旧记录冒充下载任务。
    let status = value["status"].as_str().unwrap_or("");
    if value["jobId"].as_str() != Some(key) || !terminal(status) {
        return Err(invalid("下载归档与键不符"));
    }
    let subject = value["subjectKind"].as_str().filter(|s| subject_kind(s)).ok_or_else(|| invalid("归档下载类别无效"))?;
    let hidden = value["hidden"].as_bool().ok_or_else(|| invalid("归档可见状态无效"))?;
    row["jobId"] = json!(key);
    row["subjectKind"] = json!(subject);
    row["status"] = json!(status);
    row["hidden"] = json!(hidden);
    // 在页面只显示已归档的阶段数，不下发阶段明细中的自由文本。
    if let Some(stages) = value["stages"].as_array() {
        row["stageCount"] = json!(stages.len());
    }
    if let Some(from) = positive_id(&value["retryOf"]) {
        row["retryOf"] = json!(from);
    }
    Ok(())
}

fn maintenance_row(row: &mut Value, key: &str, value: &Value) -> io::Result<()> {
    // 维护记录有独立 runId；不能拿复用的 jobId 作为历史行的唯一标识。
    let status = value["status"].as_str().unwrap_or("");
    if value["runId"].as_str() != Some(key) || !matches!(status, "complete" | "failed" | "interrupted") {
        return Err(invalid("维护归档与键不符"));
    }
    let job = positive_id(&value["jobId"]).ok_or_else(|| invalid("归档维护安装号无效"))?;
    let action = value["action"]
        .as_str()
        .filter(|s| matches!(*s, "verify" | "uninstall" | "apply" | "restore"))
        .ok_or_else(|| invalid("归档维护动作无效"))?;
    row["runId"] = json!(key);
    row["jobId"] = json!(job);
    row["status"] = json!(status);
    row["action"] = json!(action);
    row["hidden"] = json!(false);
    Ok(())
}

fn visibility_row(row: &mut Value, value: &Value) -> io::Result<()> {
    // 清空记录有自己的世代，早于第一次清空的零值也要保留。
    let rev = value["revision"].as_str().filter(|s| s.parse::<i64>().is_ok_and(|n| n >= 0)).ok_or_else(|| invalid("归档清空世代无效"))?;
    row["status"] = json!("visibility");
    row["revision"] = json!(rev);
    Ok(())
}
