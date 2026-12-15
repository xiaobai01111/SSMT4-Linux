//! 监督游戏执行器的私有请求与回执；日志捕获不替代助手的真实退出状态。

use super::super::{
    capture::{Capture, FD_ENV, Stage, framed_lines},
    session::Session,
};
use serde_json::{Value, json};
use std::{
    env,
    io::{self, Read, Write},
    process::{Child, Command, Stdio},
};

fn marked_message(line: &[u8]) -> Option<&str> {
    let message = std::str::from_utf8(line.strip_prefix(b"SSMT4_GAME_FAILURE: ")?).ok()?;
    (!message.is_empty()).then_some(message)
}

fn marked_error(input: impl Read) -> io::Result<String> {
    let mut detail = String::new();
    let mut separators = ["", "；"].into_iter();
    // 运行时警告不属于业务诊断，可能含路径；只取助手明确标注的有界行。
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

fn capture_reply(stream: impl Read, capture: &mut Capture<'_>) -> Value {
    // 管道失败不改变业务退出码，未交付的终态仍由会话租约区分。
    if capture.drain(stream).is_err() {
        capture.collector_incomplete();
    }
    json!({"completed": true})
}

fn worker_command() -> io::Result<Command> {
    // 会话只启动同一份宿主，窗口无需提供解释器或脚本路径。
    let mut command = Command::new(env::current_exe()?);
    crate::server::filesystem::runtime::release::pass_selection(&mut command)?;
    command
        .args(["game-runtime-worker", "launch"])
        .env_remove(FD_ENV)
        .env_remove("SSMT4_RUNTIME_NODE")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    Ok(command)
}

fn preparation(error: io::Error) -> (Stage, io::Error) {
    (Stage::Preparation, error)
}

fn start_worker(input: &Value, session: &Session) -> Result<(Child, Vec<u8>), (Stage, io::Error)> {
    let mut command = worker_command().map_err(preparation)?;
    session.worker(&mut command);
    // 在启动执行器之前编码快照，任何失败都不会留下孤立的执行器。
    let request = serde_json::to_vec(input).map_err(io::Error::from).map_err(preparation)?;
    command.spawn().map(|child| (child, request)).map_err(|error| (Stage::Spawn, error))
}

pub(super) fn run(input: &Value, session: &Session, capture: &mut Capture<'_>) -> io::Result<Value> {
    let (child, request) = start_worker(input, session).map_err(|(stage, error)| {
        capture.failed(stage, &error);
        error
    })?;
    supervise_worker(child, &request, capture)
}

fn supervise_worker(mut child: Child, request: &[u8], capture: &mut Capture<'_>) -> io::Result<Value> {
    // 私有 JSON 不出现在 argv；写完即关闭管道，执行器才能开始处理。
    let sent = child.stdin.take().expect("已配置执行器输入管道").write_all(request);
    // 执行器协议与业务回执分流。读取 stdout 与 wait/drain stderr 并发，内存不随游戏输出增加。
    let stream = child.stdout.take().expect("已配置执行器回执管道");
    let errors = child.stderr.take().expect("已配置执行器错误管道");
    let (value, status, detail) = std::thread::scope(|scope| -> io::Result<_> {
        let errors = scope.spawn(|| marked_error(errors));
        let value = capture_reply(stream, capture);
        let status = child.wait()?;
        Ok((value, status, errors.join().ok().and_then(Result::ok)))
    })?;
    if !status.success() {
        // 执行器状态只在没有明确业务原因时才是主要诊断。
        let reason = detail.filter(|message| !message.is_empty());
        return Err(io::Error::other(reason.unwrap_or_else(|| format!("游戏执行器退出（{status}）。"))));
    }
    sent?;
    Ok(value)
}
