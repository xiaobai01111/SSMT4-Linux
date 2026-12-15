//! 老缓存、实时扫描和修复回执共用展示投影。操作标记不进入持久化报告，执行时仍须重核原件。
use crate::server::{
    game_install::installed_metadata::recovery as game,
    metadata::{browser, game_archive, resources},
};
use serde_json::{Value, json};

pub(super) fn project(report: &mut Value) {
    let online = report[super::OFFLINE_BROWSER] != true && report["browserProfileRebuild"].is_null();
    let mut health = Health::default();
    for row in report["items"].as_array_mut().into_iter().flatten() {
        project_item(row, online);
        health.observe(row);
    }
    report["consistency"] = json!(health.conclusion(report));
}

// 缓存中同名字段一律作废，不能把上轮回执当成当前来源或游戏的授权。
fn project_item(row: &mut Value, online: bool) {
    let Some(fields) = row.as_object_mut() else { return };
    fields.retain(|field, _| !matches!(field.as_str(), "verifyGame" | "browserSource" | "browserOffline" | "unobservedBrowser"));
    match row["kind"].as_str() {
        // 旧版曾将凭据缺失列为异常，凭据始终排除在恢复动作之外。
        Some("credential") => exclude_credential(row),
        Some(game::KIND) => verify_game(row),
        Some("browser") if unobserved(row) => row["unobservedBrowser"] = json!(true),
        Some(kind) if browser::is_kind(kind) && read_only(row) => review_browser(row, online),
        _ => (),
    }
}

fn exclude_credential(row: &mut Value) {
    row["state"] = json!("excluded");
    row["reason"] = json!("dataRecovery.reason.credentialExcluded");
    row["actions"] = json!([]);
}

// 首次启动只知道来源，未产生逐项登记前不能发起带角色的复查。
fn unobserved(row: &Value) -> bool {
    row["generation"] == 0 && row["state"] == "runtime-pending" && read_only(row)
}

// 带结算凭据或存在可写操作的项目继续走原有计划，不提供逐项复查。
fn read_only(row: &Value) -> bool {
    row["actions"].as_array().is_some_and(Vec::is_empty) && row["receiptState"].is_null() && row["receiptGroup"].is_null()
}

// 只有真实的逐安装行才可发起文件校验。保留没有 source 的旧报告，拒绝备份与可单独修复的证据。
fn verify_game(row: &mut Value) {
    if !matches!(row["state"].as_str(), Some("unavailable" | "corrupted" | "missing" | "changed"))
        || row.get("source").is_some_and(|source| source != "trusted")
        || row["repairableGameEvidence"] == true
    {
        return;
    }
    // 无法识别的历史安装仍可展示，不能据此请求校验。
    let Some(key) = row["key"].as_str() else { return };
    let Ok((game, job)) = game_archive::target_key(key) else { return };
    // 任务号可超过前端安全整数范围，始终按十进制文本交接。
    row["verifyGame"] = json!({"game":game, "job":job.to_string()});
}

// 独占维护项保留离线入口。普通窗口只重读本轮仍能按摘要定位的来源。
fn review_browser(row: &mut Value, online: bool) {
    if row["reason"] == browser::OFFLINE_REQUIRED && matches!(row["state"].as_str(), Some("runtime-pending" | "unavailable")) {
        row["browserOffline"] = json!(true);
    } else if online && let Some((digest, reason)) = browser::review_source(row) {
        row["browserSource"] = json!(digest);
        row["reason"] = json!(reason);
    }
}

#[derive(Default)]
struct Health {
    attention: bool,
    waiting: bool,
    consistent: bool,
}

impl Health {
    // 来源级缺测、资源锁和等待观察不代表数据丢失。未结算的回执必须优先提示。
    fn observe(&mut self, row: &Value) {
        if !row["receiptState"].is_null() {
            self.attention = true;
            return;
        }
        let waiting = row["reason"] == resources::BUSY_REASON || row["unobservedBrowser"] == true || row["browserSource"].is_string();
        match row["state"].as_str() {
            Some("excluded") => (),
            Some("consistent") => self.consistent = true,
            Some("runtime-pending") if waiting => self.waiting = true,
            _ => self.attention = true,
        }
    }

    // 计划结算不能掩盖等待核对的来源或已发生的异常。没有受保护记录时不给出健康结论。
    fn conclusion(&self, report: &Value) -> &'static str {
        if report["pending"] == true {
            return "pendingPlan";
        }
        if self.attention || requires_recovery(report) {
            return "attention";
        }
        if self.waiting {
            return "waiting";
        }
        if unverified_private(&report["planProgress"]) {
            return "partialPrivate";
        }
        if self.consistent { "healthy" } else { "empty" }
    }
}

// 重建期间报告可能没有正常项目，仍须提示维护未完成。
fn requires_recovery(report: &Value) -> bool {
    report["mode"] == "recovery" || !report["rebuild"].is_null() || !report["browserProfileRebuild"].is_null()
}

// 仅当计划完成后，仍未验证的私有字段才单独影响健康结论。
fn unverified_private(progress: &Value) -> bool {
    progress["phase"] == "settled"
        && progress["items"].as_array().is_some_and(|rows| rows.iter().any(|row| row["privateFieldsUnverified"] == true))
}

#[cfg(test)]
mod tests;
