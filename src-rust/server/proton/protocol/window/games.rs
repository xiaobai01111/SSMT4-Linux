//! 游戏状态和计划只能描述当前安装。窗口协议始终保留十进制文本形式的代次。

use super::{Value, manifest};
use std::path::Path;

// 维护请求同时绑定游戏及安装代次。只有安装包入队会取得新的独立下载号。
pub(super) fn accepts(request: &Value, value: &Value) -> bool {
    match request["op"].as_str().unwrap_or_default() {
        "enqueueLauncherInstaller" => installer(request, value),
        "verifyGame" | "gameVerificationStatus" => verification(request, value),
        "previewRules" => value["revision"].is_string() && value["rules"].is_array(),
        "gameStatus" => value["gameId"] == request["gameId"] && status(value),
        _ => directory(request, value),
    }
}

// 目录命令只确认受理。实际文件列表及历史页分别按自己的冻结身份读取。
fn directory(request: &Value, value: &Value) -> bool {
    match text(request, "op") {
        "repairFiles" | "gameDirectoryUpdateFiles" => files(request, value),
        "bindGameDirectory"
        | "forgetGameDirectory"
        | "checkGameDirectoryUpdate"
        | "applyGameDirectoryUpdate"
        | "repairPreview"
        | "repairApply"
        | "repairCancel" => value["ok"] == true,
        "list" => request["scope"] != "history" || value["historyRevision"].as_str().is_some_and(decimal),
        _ => request["jobId"].is_null() || request["jobId"] == value["jobId"],
    }
}

// 历史修订可从零开始，非零值仍要求无前导零的十进制表示。
fn decimal(text: &str) -> bool {
    text == "0" || super::super::canonical(text)
}

fn installer(request: &Value, value: &Value) -> bool {
    let prefix = format!("{}:{}:", text(request, "gameId"), text(request, "jobId"));
    let digest = text(value, "releaseId").strip_prefix(&prefix);
    // 安装号只约束来源，下载号必须是另一条能独立控制的任务。
    value["kind"] == "launcherInstaller"
        && value["jobId"] != request["jobId"]
        && digest.is_some_and(|id| manifest::hex(id, 64))
        && Path::new(text(value, "destinationPath")).is_absolute()
}

fn verification(request: &Value, value: &Value) -> bool {
    if value["jobId"] != request["jobId"] || value["action"] != "verify" || !super::super::canonical(text(value, "runId")) {
        return false;
    }
    // 接单阶段必须先得到新运行号；不能以旧轮次的成功直接回答接单。
    let Some(run) = request.get("runId") else { return value["phase"] == "running" };
    *run == value["runId"]
        && match text(value, "phase") {
            "complete" => count(&value["verifiedFiles"]).is_some(),
            "running" | "failed" | "interrupted" => true,
            _ => false,
        }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or_default()
}

// 字节数和进度使用窗口能够精确表达的非负整数。
fn count(value: &Value) -> Option<u64> {
    value.as_u64().filter(|n| *n < (1u64 << 53))
}

fn files(request: &Value, value: &Value) -> bool {
    let (Some(total), Some(offset), Some(items)) = (count(&value["total"]), count(&request["offset"]), value["items"].as_array()) else {
        return false;
    };
    // 文件页必须与冻结规模一致，补件页始终只展示新增项。
    let replacement = request["op"] != "repairFiles";
    items.len() as u64 == total.saturating_sub(offset).min(100)
        && items.iter().all(|row| {
            let action = row["kind"] == "add" || (replacement && row["kind"] == "replace");
            action && manifest::validate_import_path(text(row, "path")).is_ok()
        })
}

// 导入、外部更新和受管补件都可能缺省，存在时必须各自满足所属流程的状态集合。
fn status(value: &Value) -> bool {
    let import = &value["imported"];
    let update = &value["externalUpdate"];
    let update_ok =
        update.is_null() || matches!(text(update, "phase"), "checking" | "ready" | "applying" | "interrupted" | "complete" | "failed");
    (import.is_null() || imported(import)) && update_ok && (value["repair"].is_null() || repair(&value["repair"], &value["installed"]))
}

fn imported(value: &Value) -> bool {
    let entry = text(value, "entry");
    // 未关联的登记没有可推导的启动文件，必须包含显式入口。
    let path_ok = if entry.is_empty() { value["associated"] == true } else { manifest::validate_import_path(entry).is_ok() };
    path_ok
        && matches!(text(value, "state"), "ready" | "offline" | "changed" | "missingEntry" | "accessDenied" | "runtimeMismatch" | "unknown")
}

// 补件必须有同一代次的安装及其发布选项，不能仅凭旧令牌恢复。
fn repair(value: &Value, installed: &Value) -> bool {
    if installed["jobId"] != value["jobId"] || !Path::new(text(installed, "gameDir")).is_absolute() {
        return false;
    }
    if !["channel", "quality"].into_iter().all(|k| installed[k].as_str().is_some_and(manifest::valid_choice)) {
        return false;
    }
    let phase = text(value, "phase");
    let progress = value.get("progress").is_none_or(|p| progress(p, phase));
    let error = value.get("error").is_none_or(|e| e.as_str().is_some_and(|s| !s.trim().is_empty()));
    progress && error && plan(value, phase)
}

// 无计划不等于零缺件。仅当版本和两项计数齐备时才允许展示健康结论。
fn plan(value: &Value, phase: &str) -> bool {
    let version = text(value, "version");
    let complete = !version.trim().is_empty()
        && manifest::valid_choice(version)
        && count(&value["missingFiles"]).is_some()
        && count(&value["downloadBytes"]).is_some();
    let empty = ["version", "missingFiles", "downloadBytes"].into_iter().all(|k| value.get(k).is_none());
    let clean = value.get("error").is_none();
    let missing = value["missingFiles"] != 0;
    match phase {
        "ready" | "applying" | "interrupted" | "complete" => complete && missing && (phase == "interrupted" || clean),
        "healthy" => complete && !missing && value["downloadBytes"] == 0 && clean,
        "checking" | "publisherOnly" | "insufficientEvidence" => empty && (phase != "checking" || clean),
        "failed" | "cancelled" => empty || (complete && (missing || value["downloadBytes"] == 0)),
        _ => false,
    }
}

// 字节计数依附于当前文件，且只有实际执行中的阶段可以携带进度。
fn progress(value: &Value, phase: &str) -> bool {
    let stage = match phase {
        "checking" => value["stage"] == "scanning",
        "applying" => matches!(text(value, "stage"), "downloading" | "rechecking" | "writing" | "verifying"),
        _ => false,
    };
    let path = value.get("currentFile");
    let bytes = value.get("fileBytes").is_some() || value.get("fileSize").is_some();
    stage
        && ordered(&value["completed"], &value["total"])
        && path.is_none_or(|p| p.as_str().is_some_and(|s| manifest::validate_import_path(s).is_ok()))
        && (!bytes || (path.is_some() && ordered(&value["fileBytes"], &value["fileSize"])))
}

fn ordered(done: &Value, total: &Value) -> bool {
    count(done).zip(count(total)).is_some_and(|(a, b)| a <= b)
}
