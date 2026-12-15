//! 旧客户端仍提交裸请求。
//! 带诊断号的请求使用同一业务解析器，绝不重放失败的命令。
use super::{
    jobs::Center,
    protocol::{self, Client},
};
use crate::logging::{Event, Level};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::{io, time::Instant};

#[derive(Debug, thiserror::Error)]
#[error("{cause}")]
pub(super) struct Reported {
    pub id: String,
    #[source]
    pub(super) cause: io::Error,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Envelope<'a> {
    operation_id: &'a str,
    #[serde(borrow)]
    request: &'a RawValue,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Context<'a> {
    op: &'a str,
    job_id: Option<&'a str>,
    game_id: Option<&'a str>,
}

fn route(center: &Center<'_>, line: &[u8], client: Client) -> io::Result<protocol::Value> {
    // 带诊断号与裸请求共用同一路由，缓存操作仍由下载中心的生命周期管理。
    match center.cache.dispatch_if_supported(line) {
        Some(reply) => reply.map(protocol::Value::Cache),
        None => protocol::dispatch(center, line, client),
    }
}

pub(super) fn dispatch(center: &Center<'_>, bytes: &[u8]) -> io::Result<protocol::Value> {
    let Ok(envelope) = serde_json::from_slice::<Envelope>(bytes) else {
        return route(center, bytes, Client::Cli);
    };
    requested(center, (envelope.request, Some(envelope.operation_id)), Client::Cli)
}

// 窗口消息从已验证的通道进入，旧 CLI 的裸请求和诊断信封继续兼容。
pub(super) fn requested(center: &Center<'_>, (request, id): (&RawValue, Option<&str>), client: Client) -> io::Result<protocol::Value> {
    let raw = request.get();
    let Some(id) = id else {
        return route(center, raw.as_bytes(), client);
    };
    if !crate::logging::valid_operation(id) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "诊断编号无效"));
    }
    let context: Context = serde_json::from_str(raw)?;
    // 操作耗时从正式分派开始，不受墙钟校准影响。
    let start = Instant::now();
    // 保留原始 JSON 字节，重复字段和非法请求仍由正式协议拒绝。
    let result = route(center, raw.as_bytes(), client);
    let event = context.event(&result, id);
    event.elapsed_since(start).record();
    // 只有已上报的错误才回显诊断号，
    // 桌面仍可补记协议或传输故障。
    result.map_err(|cause| io::Error::new(cause.kind(), Reported { id: id.into(), cause }))
}

impl Context<'_> {
    fn event(&self, result: &io::Result<protocol::Value>, operation: &str) -> Event {
        let mut event = match result {
            Ok(_) => Event::new(Level::Info, ("download_center", self.op), "下载中心操作已完成"),
            Err(error) => Event::new(Level::Error, ("download_center", self.op), "下载中心操作失败").with_error("DOWNLOAD_COMMAND", error),
        };
        event.operation_id = Some(operation.into());
        event.game_id = self.game_id.map(str::to_owned);
        // 请求可能在取得任务快照前被拒绝，此时使用输入任务号。
        event.task_id = self.job_id.map(str::to_owned);
        // 入队之前没有父号，使用执行后的权威回执连接后续工人事件。
        if let Ok(protocol::Value::Job(job)) = result {
            event.task_id = Some(job.job_id.to_string());
            event.phase = Some(job.phase.clone());
        }
        event
    }
}
