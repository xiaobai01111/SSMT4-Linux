//! 窗口与 CLI 共享下载中心。恢复窗口仅能申请校验及查询这一轮的结果。

mod games;
#[cfg(test)]
mod tests;

use super::{Center, Client, RemoteMod, Request, manifest};
use crate::server::{
    cache_management::Host,
    migoto::remote_mods::valid_grant_field,
    proton::{catalog, operation},
};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{io, path::Path};

// 不先转换成对象，避免重复字段在正式请求类型检查之前被覆盖。
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub(in crate::server::proton) struct Envelope<'a> {
    window: &'a str,
    operation_id: Option<&'a str>,
    #[serde(borrow)]
    request: &'a RawValue,
}

impl Envelope<'_> {
    // 同步完成唯一一次分派，复用原有记账路径，保留回执上的原生操作号。
    pub(in crate::server::proton) fn dispatch(&self, center: &Center<'_>) -> io::Result<Value> {
        self.respond(|| {
            let reply = operation::requested(center, (self.request, self.operation_id), Client::Window)?;
            Ok(serde_json::to_value(reply)?)
        })
    }

    // 校验失败时不进入任务队列、账本或诊断记录。只有通过来源检查的请求能执行一次。
    fn respond(&self, run: impl FnOnce() -> io::Result<Value>) -> io::Result<Value> {
        let raw = self.request.get();
        let request: Value = serde_json::from_str(raw)?;
        let Some(target) = self.authorize(raw, &request) else {
            return Ok(json!({"rejected":true}));
        };
        match run() {
            Ok(result) => Ok(target.reply(&request, result)),
            Err(error) => self.expected(target, error),
        }
    }

    // 以正式请求类型授权，拒绝未登记命令、多余字段、非法任务号和畸形令牌。
    // 即使通道接到合法的其他请求类型，也不能跨越恢复窗口的权限。
    fn authorize(&self, raw: &str, request: &Value) -> Option<Target> {
        if self.window == "cache" {
            return Host::window_request(raw, request).map(|action| Target::Cache { polling: action.polling() });
        }
        let command = serde_json::from_str::<Request>(raw).ok()?;
        let allowed = match self.window {
            "game-verification" => matches!(command, Request::VerifyGame(_) | Request::GameVerificationStatus { .. }),
            "downloads" => !matches!(command, Request::GameVerificationStatus { .. }),
            _ => false,
        };
        if !allowed || !download_fields(request) {
            return None;
        }
        target(command)
    }

    // 过期的只读快照由页面重新申请，不能把一条正常的会话切换记录成故障。
    fn expected(&self, target: Target, error: io::Error) -> io::Result<Value> {
        if matches!(target, Target::Cache { polling: true })
            && self.operation_id.is_none()
            && let Some(issue) = crate::UiIssue::from_io(&error)
            && matches!(issue.code, "CACHE_SCAN_EXPIRED" | "CACHE_CLEANUP_EXPIRED")
        {
            return Ok(json!({"error":error.to_string(), "errorCode":issue.code, "expected":true}));
        }
        Err(error)
    }
}

// 普通下载参数只接受文本和数字。拒绝显式空许可及枚举的嵌套对象表示。
// 多个安装操作共用同一个清单标识约束。
fn download_fields(request: &Value) -> bool {
    let Some(fields) = request.as_object() else { return false };
    fields.values().all(|v| v.is_string() || v.is_number()) && request["gameId"].as_str().is_none_or(manifest::valid_id)
}

// 入队前固定待核对的资源身份。只记录已有公开标识，绝不保留附件许可。
enum Target {
    Cache { polling: bool },
    Package(&'static str, String),
    General,
}

// 清单引用、目录入口和附件使用各自原有的解析器。
fn target(request: Request) -> Option<Target> {
    match request {
        Request::Enqueue { kind, release_id } => {
            (crate::server::proton::version_library::valid_component_id(&kind) && catalog::valid_id(&release_id)).then_some(Target::General)
        }
        Request::EnqueueLoaderRelease { source, version } => {
            (manifest::valid_id(&source) && catalog::valid_id(&version)).then(|| Target::Package("migoto", format!("{source}:{version}")))
        }
        Request::EnqueueRemoteMod { game, task, workspace, provider, item, file, name, grant } => {
            let attachment = RemoteMod { game, task: task.0, workspace, provider, item, file, name };
            remote(attachment, grant.as_deref())
        }
        Request::BindGameDirectory { root, entry, .. } => {
            let relative = entry.is_empty() || manifest::validate_import_path(&entry).is_ok();
            (relative && Path::new(&root).is_absolute() && !root.chars().any(char::is_control)).then_some(Target::General)
        }
        _ => Some(Target::General),
    }
}

fn remote(attachment: RemoteMod, grant: Option<&str>) -> Option<Target> {
    // 授权内容不属于回执身份。实际能力、协议和附件由远程来源服务核对。
    let accepted = grant.is_none_or(valid_grant_field);
    (accepted && attachment.valid()).then(|| Target::Package("remoteMod", attachment.release_id()))
}

impl Target {
    // 原生请求可能已执行成功。投影失败只报告协议错误，不能隐式重试写命令。
    fn reply(self, request: &Value, value: Value) -> Value {
        let valid = match self {
            Self::Cache { .. } => Host::window_reply(request, &value),
            Self::Package(kind, id) => value["kind"] == kind && value["releaseId"] == id,
            Self::General => games::accepts(request, &value),
        };
        if !valid {
            return json!({"error":"下载中心回执格式无效。","errorCode":"DOWNLOAD_INVALID_REPLY"});
        }
        // 允许带故障的安装快照完整返回；编号只属于快照内部那一条故障。
        // 直接移交快照，避免为整页任务再分配一次副本。
        let mut reply = json!({});
        if request["op"] == "gameStatus" && value["error"].is_string() {
            reply["embedded"] = Value::Bool(true);
        }
        reply["value"] = value;
        reply
    }
}
