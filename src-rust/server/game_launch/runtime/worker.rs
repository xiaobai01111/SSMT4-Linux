//! 监督 Node 助手的私有请求与回执；日志捕获不替代助手的真实退出状态。

use super::super::{
    capture::{Capture, FD_ENV, Stage, framed_lines},
    session::Session,
};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    path::PathBuf,
    process::{Child, Command, Stdio},
};

fn marked_message(line: &[u8]) -> Option<&str> {
    let message = std::str::from_utf8(line.strip_prefix(b"SSMT4_GAME_FAILURE: ")?).ok()?;
    (!message.is_empty()).then_some(message)
}

fn marked_error(input: impl Read) -> io::Result<String> {
    let mut detail = String::new();
    let mut separators = ["", "；"].into_iter();
    // Node 自己的警告不属于业务诊断，可能含路径；只取助手明确标注的有界行。
    framed_lines(input, 4096, |line| {
        let Some(message) = marked_message(line) else {
            return;
        };
        // 游戏和后置脚本都失败时保留两者；不能让最后一个阶段覆盖已有的退出证据。
        let Some(separator) = separators.next() else {
            return;
        };
        detail.push_str(separator);
        detail.extend(message.chars().take(512));
    })?;
    Ok(detail)
}

fn worker_reply(stream: impl Read, capture: Option<&mut Capture<'_>>) -> io::Result<Value> {
    match capture {
        Some(capture) => Ok(capture_reply(stream, capture)),
        None => bounded_reply(stream),
    }
}

fn capture_reply(stream: impl Read, capture: &mut Capture<'_>) -> Value {
    // 管道失败不改变业务退出码，未交付的终态仍由会话租约区分。
    if capture.drain(stream).is_err() {
        capture.collector_incomplete();
    }
    json!({"completed": true})
}

fn bounded_reply(mut stream: impl Read) -> io::Result<Value> {
    // 预览可包含长参数。过长的 JSON 拒绝整份回执，余下字节继续排空。
    const LIMIT: usize = 16 * 1024 * 1024;
    let mut bytes = Vec::new();
    stream.by_ref().take(LIMIT as u64 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > LIMIT {
        io::copy(&mut stream, &mut io::sink())?;
        return Err(io::Error::other("启动回执超过限制。"));
    }
    Ok(serde_json::from_slice(&bytes)?)
}

fn node_command(action: &str) -> io::Result<Command> {
    // 解释器由桌面宿主选择；不执行渲染器提供的程序或脚本文本。
    let node = env::var_os("SSMT4_RUNTIME_NODE")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::other("请在桌面应用中使用游戏启动功能。"))?;
    let script = env::current_dir()?.join("electron/library/game-runtime/worker.mjs");
    let mut command = Command::new(node);
    // Node 只取得三个标准流；fd 3 标记也不能传给游戏或脚本。
    command
        .arg(script)
        .arg(action)
        .env_remove(FD_ENV)
        .env("ELECTRON_RUN_AS_NODE", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

fn preparation(error: io::Error) -> (Stage, io::Error) {
    (Stage::Preparation, error)
}

fn start_worker(action: &str, input: &Value, session: Option<&Session>) -> Result<(Child, Vec<u8>), (Stage, io::Error)> {
    let mut command = node_command(action).map_err(preparation)?;
    if let Some(session) = session {
        session.worker(&mut command);
    }
    // 在启动解释器之前编码快照，任何失败都不会留下孤立的执行器。
    let request = serde_json::to_vec(input).map_err(io::Error::from).map_err(preparation)?;
    command.spawn().map(|child| (child, request)).map_err(|error| (Stage::Spawn, error))
}

pub(super) fn run(action: &str, input: &Value, managed: Option<(&Session, &mut Capture<'_>)>) -> io::Result<Value> {
    let (session, mut capture) = managed.unzip();
    let (child, request) = start_worker(action, input, session).map_err(|(stage, error)| {
        if let Some(capture) = &mut capture {
            capture.failed(stage, &error);
        }
        error
    })?;
    supervise_worker(child, &request, capture)
}

fn supervise_worker(mut child: Child, request: &[u8], capture: Option<&mut Capture<'_>>) -> io::Result<Value> {
    // 私有 JSON 不出现在 argv；写完即关闭管道，Node 才能开始处理。
    let sent = child.stdin.take().expect("已配置执行器输入管道").write_all(request);
    // 执行器协议与业务回执分流。读取 stdout 与 wait/drain stderr 并发，内存不随游戏输出增加。
    let stream = child.stdout.take().expect("已配置执行器回执管道");
    let errors = child.stderr.take().expect("已配置执行器错误管道");
    let (value, status, detail) = std::thread::scope(|scope| -> io::Result<_> {
        let errors = scope.spawn(|| marked_error(errors));
        let value = worker_reply(stream, capture);
        let status = child.wait()?;
        Ok((value, status, errors.join().ok().and_then(Result::ok)))
    })?;
    if !status.success() {
        // 执行器状态只在没有明确业务原因时才是主要诊断。
        let reason = detail.filter(|message| !message.is_empty());
        return Err(io::Error::other(reason.unwrap_or_else(|| format!("游戏执行器退出（{status}）。"))));
    }
    let reply = value?;
    sent?;
    Ok(reply)
}
