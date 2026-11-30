//! Git 的原始诊断可能回显私有路径或引用。
//! 只将固定类别附在既有失败上。

use crate::server::process_output::drain;
use std::{
    io::{self, PipeReader},
    process::{Command, Stdio},
    thread,
};

fn category(stderr: PipeReader, stop: PipeReader) -> io::Result<&'static str> {
    let mut prefix = Vec::with_capacity(4096);
    // 只保存最多 4 KiB；达到上限之后仍排空，以免 stderr 写满阻塞 Git 的 stdout。
    drain(stderr, stop, |bytes| {
        let count = (4096 - prefix.len()).min(bytes.len());
        prefix.extend_from_slice(&bytes[..count]);
    })?;
    let sample = String::from_utf8_lossy(&prefix).to_ascii_lowercase();
    let known = [
        ("permission denied", "权限不足"),
        ("not a git repository", "目录缺少 Git 仓库"),
        ("needed a single revision", "无法解析指定引用"),
        ("bad object", "Git 对象无效"),
        ("not a valid object", "Git 对象无效"),
        ("no space left on device", "磁盘空间不足"),
        ("corrupt", "Git 对象损坏"),
    ];
    Ok(known.iter().find(|(text, _)| sample.contains(text)).map_or("", |(_, reason)| reason))
}

pub(super) fn with_summary<T>(cmd: &mut Command, run: impl FnOnce(&mut Command) -> io::Result<T>) -> io::Result<T> {
    // 诊断设备不足时沿用该查询的原有行为；
    // 增加诊断不能阻止读取本地资源。
    let pipes = io::pipe().and_then(|output| Ok((output, io::pipe()?)));
    let Ok(((reader, writer), (stop, signal))) = pipes else {
        return run(cmd.stderr(Stdio::null()));
    };
    thread::scope(|scope| {
        let collector = thread::Builder::new().name("git-diagnostic".into()).spawn_scoped(scope, move || category(reader, stop));
        let Ok(collector) = collector else {
            return run(cmd.stderr(Stdio::null()));
        };
        let result = run(cmd.stderr(writer));
        drop(signal);
        // 子进程被超时回收或后代保留了写端时也能结束，诊断采集失败保留原始错误。
        let reason = collector.join().ok().and_then(Result::ok).unwrap_or("");
        result.map_err(|error| contextual(cmd, error, reason))
    })
}

fn contextual(cmd: &Command, error: io::Error, reason: &str) -> io::Error {
    let verb =
        cmd.get_args().filter_map(|arg| arg.to_str()).find(|arg| matches!(*arg, "rev-parse" | "ls-tree" | "cat-file")).unwrap_or("query");
    // 只回显已知的 Git 子命令，设备路径、对象参数和环境均不附带。
    let detail = if reason.is_empty() { String::new() } else { format!(" · {reason}") };
    io::Error::new(error.kind(), format!("git {verb}: {error}{detail}"))
}
