//! 私有管道每次传输一个 JSON 对象。事件回执表示已处理，不代表写盘；flush 为输出屏障。

use super::{Event, Level, Logger, control};
use serde::Deserialize;
use serde_json::{Value, value::RawValue};
use std::io::{self, BufRead, Read, Write};

// 上限包括 UTF-8 内容与末尾换行，与 Electron 的按字节限额一致。
const FRAME_BYTES: u64 = 64 * 1024;
// 字节限制约束内存，条数限制避免小事件独占整个连接。
const BATCH_EVENTS: usize = 64;

// 来源只取决于主进程选择的封套，不信任页面提供的 target、PID 或会话号。
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum HostEvent {
    Native(Event),
    Electron(Event),
    External(Event),
}

// 每条事件独立解码，Unicode 或字段错误不能掩盖相邻记录。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ExternalBatch<'a> {
    #[serde(borrow)]
    events: Vec<&'a RawValue>,
}

impl Logger {
    /// 握手声明统一的输出等级，原生适配器仍可提交带原始等级的事件。
    pub fn serve(&self, mut input: impl BufRead, mut reply: impl Write) -> io::Result<()> {
        let hello = serde_json::json!({
            "v": 2, "sessionId": self.id,
            "levels": [Level::Debug, Level::Info, Level::Warning, Level::Error],
        });
        writeln!(reply, "{hello}")?;
        reply.flush()?;
        let mut bytes = Vec::new();
        // 单管道按序应答，实时读取从不等待输出设备。
        while next_frame(&mut input, &mut bytes)? {
            self.accept_frame(&bytes, &mut reply)?;
            reply.flush()?;
        }
        Ok(())
    }

    fn accept_frame(&self, bytes: &[u8], reply: &mut impl Write) -> io::Result<()> {
        if let Ok(cmd) = serde_json::from_slice::<control::Command>(bytes) {
            return control::reply(self.deliver_command(cmd), reply);
        }
        writeln!(reply, "{}", event_status(self.deliver_frame(bytes)))
    }

    // 无论批量提交还是管理操作，都必须先验证外层封套。
    fn deliver_command(&self, cmd: control::Command<'_>) -> io::Result<Value> {
        cmd.validate()?;
        match cmd.action.as_str() {
            "batch" => self.submit_batch(cmd.checked_args()?),
            "externalBatch" => self.submit_external_batch(cmd.args),
            action => self.control(action, cmd.checked_args()?),
        }
    }

    fn submit_batch(&self, args: Value) -> io::Result<Value> {
        let events = batch_events(args)?;
        let count = events.len();
        let mut dropped = 0;
        // 队列反压不使整批失败；回执按实际接纳和丢弃条数计数。
        for event in events {
            match self.nuxt(event) {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => dropped += 1,
                Err(error) => return Err(error),
            }
        }
        Ok(serde_json::json!({"accepted": count - dropped, "dropped": dropped}))
    }

    fn submit_external_batch(&self, args: &RawValue) -> io::Result<Value> {
        let ExternalBatch { events } = serde_json::from_str(args.get())?;
        let count = events.len();
        if !(1..=BATCH_EVENTS).contains(&count) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "批量日志条数无效"));
        }
        let (mut dropped, mut rejected) = (0, 0);
        // 遵从接收顺序，坏事件或队列满不能跳过同一帧内的后续事件。
        for item in events {
            let result = serde_json::from_str(item.get()).map_err(io::Error::from).and_then(|event| self.external(event));
            match result {
                Ok(()) => (),
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => dropped += 1,
                // 无效或入口已关闭都发生在入队前，不能算作未确认的传输。
                Err(_) => rejected += 1,
            }
        }
        Ok(serde_json::json!({"accepted": count - dropped - rejected, "dropped": dropped, "rejected": rejected}))
    }

    fn deliver_frame(&self, bytes: &[u8]) -> io::Result<()> {
        // 没有宿主封套的是兼容旧版的页面事件，只能使用页面来源。
        if let Ok(event) = serde_json::from_slice::<Event>(bytes) {
            return self.nuxt(event);
        }
        match serde_json::from_slice(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))? {
            HostEvent::Native(event) => self.rust(event),
            HostEvent::Electron(event) => self.electron(event),
            HostEvent::External(event) => self.external(event),
        }
    }
}

fn event_status(result: io::Result<()>) -> &'static str {
    match result {
        Ok(()) => "ok",
        Err(error) if error.kind() == io::ErrorKind::InvalidData => "invalid event",
        // 入队满是确知未接收，不与协议无效或未知写入错误共用回执。
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => "busy",
        Err(_) => "write failed",
    }
}

fn batch_events(mut args: Value) -> io::Result<Vec<Event>> {
    let events: Vec<Event> = serde_json::from_value(args["events"].take())?;
    if !(1..=BATCH_EVENTS).contains(&events.len()) {
        return Err(io::Error::other("批量日志条数无效"));
    }
    // 全批先校验，字段错误不得让一批请求静默只生效一半。
    for event in &events {
        event.validate()?;
    }
    Ok(events)
}

fn next_frame(input: &mut impl BufRead, bytes: &mut Vec<u8>) -> io::Result<bool> {
    bytes.clear();
    let count = input.take(FRAME_BYTES + 1).read_until(b'\n', bytes)?;
    // 只有两帧之间的 EOF 是正常关闭；读到一部分就必须检查结束符。
    if count == 0 {
        return Ok(false);
    }
    // 异常退出留下的截断帧不能当成完整事件，也不写入日志。
    if count as u64 > FRAME_BYTES || bytes.last() != Some(&b'\n') {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "日志帧过长或缺少结束符"));
    }
    Ok(true)
}
