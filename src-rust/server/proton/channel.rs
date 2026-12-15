//! 私有套接字每条连接只处理一问一答。耗时的网络和安装操作不占监听线程。

use super::{
    frame,
    jobs::{Center, bounded},
    kind::Kind,
    protocol,
};
use crate::UiIssue;
use crate::server::download::DownloadManager;
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    fs::Permissions,
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::{
        fs::PermissionsExt,
        net::{UnixListener, UnixStream},
    },
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Duration,
};

// 窗口仅继承宿主的私有地址，不能因连接故障另启下载队列。
pub const SOCKET: &str = "SSMT4_DOWNLOAD_SOCKET";
// 旧 CLI 仍可连接其调用方提供的套接字。新窗口只接收当前协议变量。
#[doc(hidden)]
pub const LEGACY_SOCKET: &str = "SSMT4_PROTON_SOCKET";
// 请求只包含标识和操作；响应需要容纳一页任务和各自有界的错误文本。
const REQUEST: u64 = 4096;
const RESPONSE: u64 = 1024 * 1024;

// 单个不写换行或不读取结果的客户端不应永久占住监听线程。
fn stream_limits(stream: &UnixStream) -> io::Result<()> {
    let timeout = Some(Duration::from_secs(2));
    stream.set_read_timeout(timeout)?;
    stream.set_write_timeout(timeout)
}

// 两端都把换行计入上限；EOF 不代表一个完整的 JSON 消息。
fn line(stream: &UnixStream, limit: u64) -> io::Result<Vec<u8>> {
    let mut frame = Vec::new();
    BufReader::new(stream).take(limit).read_until(b'\n', &mut frame)?;
    if frame.pop() != Some(b'\n') {
        return Err(io::Error::other("协议帧超长或缺少换行符"));
    }
    Ok(frame)
}

// 成功与失败互斥，不让读取方把空的任务列表误认为通信故障。
#[derive(Serialize)]
#[serde(untagged)]
enum Reply<'a> {
    Success {
        value: &'a protocol::Value,
    },
    Error {
        error: &'a str,
        #[serde(rename = "operationId", skip_serializing_if = "Option::is_none")]
        operation_id: Option<&'a str>,
        #[serde(flatten)]
        issue: Option<&'a UiIssue>,
    },
}

fn handle(center: &Center<'_>, mut stream: UnixStream) -> io::Result<()> {
    stream_limits(&stream)?;
    let request = match line(&stream, REQUEST) {
        Ok(bytes) => bytes,
        Err(error) => return write_failure(&mut stream, &error),
    };
    dispatch(center, &mut stream, &request)
}

// 窗口、CLI 和后台工人共享同一个中心。窗口额外约束通道权限和展示快照。
fn dispatch(center: &Center<'_>, stream: &mut UnixStream, request: &[u8]) -> io::Result<()> {
    if let Ok(envelope) = serde_json::from_slice::<protocol::window::Envelope>(request) {
        return match envelope.dispatch(center) {
            Ok(reply) => write_reply(stream, reply),
            Err(error) => write_failure(stream, &error),
        };
    }
    match super::operation::dispatch(center, request) {
        Ok(value) => write_reply(stream, Reply::Success { value: &value }),
        Err(error) => write_failure(stream, &error),
    }
}

fn write_failure(stream: &mut UnixStream, error: &io::Error) -> io::Result<()> {
    // 传输或解码失败尚无业务操作号，但仍应把原始诊断传给客户端。
    let cause = error.to_string();
    let reported = error.get_ref().and_then(|e| e.downcast_ref::<super::operation::Reported>());
    write_reply(
        stream,
        Reply::Error {
            error: bounded(&cause),
            operation_id: reported.map(|e| e.id.as_str()),
            issue: UiIssue::from_io(reported.map_or(error, |e| &e.cause)),
        },
    )
}

fn write_reply(stream: &mut UnixStream, reply: impl Serialize) -> io::Result<()> {
    // 序列化与上限检查都必须先于写入；不能发出半条正常回执后再补发错误。
    // 字节预算须为最后的换行留出一字节，超长时只发送独立的错误帧。
    let bytes = serde_json::to_vec(&reply)?;
    if bytes.len() >= RESPONSE as usize {
        return stream.write_all(b"{\"error\":\"Response too large\",\"errorCode\":\"DOWNLOAD_REPLY_TOO_LARGE\"}\n");
    }
    stream.write_all(&bytes)?;
    stream.write_all(b"\n")
}

fn serve_clients(center: &Center<'_>, listener: &UnixListener, closed: &AtomicBool) -> io::Result<()> {
    let (send, receive) = sync_channel(8);
    let clients = Mutex::new(receive);
    thread::scope(|scope| {
        // 固定池处理本地来源校验和确认请求；监听线程不读取计划、不哈希、不创建向导。
        for _ in 0..4 {
            scope.spawn(|| answer(center, &clients));
        }
        accept_clients(listener, closed, send)
    })
}

fn accept_clients(listener: &UnixListener, closed: &AtomicBool, send: SyncSender<UnixStream>) -> io::Result<()> {
    for socket in listener.incoming() {
        let stream = socket?;
        if closed.load(Ordering::Acquire) {
            break;
        }
        // 有界队列在繁忙时施加背压；失败表示整个请求池已退出而非某个客户端断线。
        let queued = send.send(stream);
        queued.map_err(|_| io::Error::other("下载中心客户端线程已退出"))?;
    }
    Ok(())
}

fn answer(center: &Center<'_>, clients: &Mutex<Receiver<UnixStream>>) {
    loop {
        // 只为取得连接暂借接收器；执行时各客户端互不持锁。
        let request = clients.lock().unwrap_or_else(|e| e.into_inner()).recv();
        let Ok(stream) = request else { break };
        // 超时或对端关闭只丢弃本次快照，不改变任务所有权或控制意图。
        let _client = handle(center, stream);
    }
}

// 先建私有目录再 bind，避免套接字可见与设置访问权限之间的窗口。
// 临时目录的寿命覆盖监听和全部 worker，工作线程不会随着某个窗口析构。
pub fn with_install_socket<T>(manager: &DownloadManager, run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    serve_socket(manager, true, run)
}

// 单次 CLI 安装只触发业务结算。桌面宿主还可在恢复结束后安排启动清理。
pub(super) fn serve_socket<T>(manager: &DownloadManager, desktop: bool, run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let session = tempfile::Builder::new().permissions(Permissions::from_mode(0o700)).tempdir()?;
    let address = session.path().join("proton.sock");
    let listener = UnixListener::bind(&address)?;
    let center = Center::attach(manager)?;
    if desktop {
        center.cache.request_startup()?;
    }
    center.serve(|| serve_session(&center, (listener, &address), run))
}

// 关闭顺序是停止领单、结束接收、等待正在安装的工作线程，最后释放下载锁。
fn serve_session<T>(center: &Center<'_>, socket: (UnixListener, &Path), run: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let (listener, address) = socket;
    let closed = AtomicBool::new(false);
    thread::scope(|scope| {
        let worker = scope.spawn(|| serve_clients(center, &listener, &closed));
        let result = run(address);
        center.stop_accepting();
        // 私有连接唤醒 accept；即使最后一个窗口没有打开中心，后台线程也能退出。
        closed.store(true, Ordering::Release);
        let _wake = UnixStream::connect(address)?;
        worker.join().map_err(|_| io::Error::other("下载中心监听线程异常退出"))??;
        result
    })
}

// CLI 没有另外一套安装执行路径，即使当前进程自己持有宿主也使用相同协议。
fn call(socket: &Path, request: &Value) -> io::Result<Value> {
    let mut stream = UnixStream::connect(socket)?;
    stream_limits(&stream)?;
    serde_json::to_writer(&mut stream, request)?;
    stream.write_all(b"\n")?;
    // 每个调用只接受当前连接的一条有界回执。
    let mut reply: Value = serde_json::from_slice(&line(&stream, RESPONSE)?)?;
    if let Some(error) = reply["error"].as_str() {
        return Err(io::Error::other(error.to_owned()));
    }
    // 成功数据的形状由操作决定；这里只要求回执携带 value 字段。
    reply.get_mut("value").map(Value::take).ok_or_else(|| io::Error::other("下载中心回执缺少任务"))
}

// 只观察入队回执中的 jobId，不能在轮询时用版本名查询另一轮重装。
pub(super) fn observe(socket: &Path, (kind, id): (Kind, &str), out: &mut impl Write) -> io::Result<()> {
    let mut job = call(socket, &json!({ "op":"enqueue", "kind":kind, "releaseId":id }))?;
    let query = json!({"op":"get", "jobId":job["jobId"]});
    loop {
        // 保留 CLI 的阶段 JSON 行；监听方中断不会向宿主发送取消。
        let terminal = matches!(job["phase"].as_str(), Some("complete" | "cancelled" | "failed"));
        frame(out, job)?;
        if terminal {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(350));
        job = call(socket, &query)?;
    }
}

/// 独立 CLI 调用方持有标准输入。就绪回执后不再写标准输出。
pub fn download_center_host() -> io::Result<()> {
    crate::server::with_download_service(|manager| with_install_socket(manager, host_session))?
}

fn host_session(socket: &Path) -> io::Result<()> {
    // 就绪后不再探测窗口；最后一个标准输入写入端关闭才允许宿主释放服务。
    frame(&mut io::stdout().lock(), json!({ "socket":socket }))?;
    io::copy(&mut io::stdin().lock(), &mut io::sink()).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failure_reply_keeps_raw_diagnostic_and_optional_ui_issue() -> serde_json::Result<()> {
        let issue = UiIssue::new("TEST_CODE", "diagnostic /fixture/path").param("path", "/fixture/path".into());
        let reply = Reply::Error { error: "diagnostic /fixture/path", operation_id: Some("fixture-id"), issue: Some(&issue) };
        assert_eq!(
            serde_json::to_value(reply)?,
            json!({"error":"diagnostic /fixture/path","operationId":"fixture-id",
                   "errorCode":"TEST_CODE","errorParams":{"path":"/fixture/path"}})
        );
        let raw = Reply::Error { error: "raw fault", operation_id: None, issue: None };
        assert_eq!(serde_json::to_value(raw)?, json!({"error":"raw fault"}));
        Ok(())
    }
}
