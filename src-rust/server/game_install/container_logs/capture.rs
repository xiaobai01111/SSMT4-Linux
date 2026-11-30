//! 默认通过内核同时丢弃两条标准流。显式请求正文时才合并进有界采集管道。
//! 两种模式都不把日志文件 FD 交给向导或改变其文件大小限制。

use super::LIMIT;
use crate::server::process_output::drain;
use std::{
    fs::File,
    io::{self, Write},
    process::{Command, ExitStatus, Stdio},
    thread,
};

// 第一个非空块才独占创建文件。权限错误、磁盘满或额度耗尽只停写，仍须排空管道。
fn prefix(create: impl FnOnce() -> io::Result<File>, warning: &mut Option<String>) -> impl FnMut(&[u8]) {
    let mut first = Some(create);
    let mut file = None;
    let mut left = LIMIT;
    move |bytes| {
        if let Some(open) = first.take() {
            file = observe(open(), "创建", warning);
        }
        let Some(dest) = file.as_mut() else {
            return;
        };
        let count = left.min(bytes.len());
        left -= count;
        let written = observe(dest.write_all(&bytes[..count]), "写入", warning);
        if written.is_none() || left == 0 {
            file = None;
        }
    }
}

// 退出回执只携带阶段和系统原因；
// 文件名、游戏输出和向导环境留在专属目录。
fn observe<T>(result: io::Result<T>, stage: &str, warning: &mut Option<String>) -> Option<T> {
    result
        .map_err(|error| {
            *warning = Some(format!("{stage}容器日志失败 · {:?} (errno {:?})", error.kind(), error.raw_os_error()));
        })
        .ok()
}

pub(super) fn run(
    mut command: Command,
    raw: Option<impl FnOnce() -> io::Result<File> + Send>,
    warning: &mut Option<String>,
) -> io::Result<ExitStatus> {
    command.env_remove("SSMT4_RAW_INSTALLER_LOG");
    let Some(create) = raw else {
        // 不建立管道或日志目录；大输出及继承写端的后代不能阻碍向导退出。
        return command.stdout(Stdio::null()).stderr(Stdio::null()).status();
    };
    let (pipe, writer) = io::pipe()?;
    let (stop, signal) = io::pipe()?;
    command.stdout(writer.try_clone()?).stderr(writer);
    thread::scope(|scope| {
        // 在 exec 前取得读者。原有 stdin 租约和图形会话不变，也不经 shell 重构参数。
        let reader =
            thread::Builder::new().name("container-log".into()).spawn_scoped(scope, move || drain(pipe, stop, prefix(create, warning)))?;
        let status = command.status();
        drop(signal);
        // 停止信号优先于继续读取；向导大量输出、完全静默或遗留后代都不会卡住退出回执。
        let drained = reader.join().map_err(|_| io::Error::other("容器日志接收线程意外退出"));
        let status = status?;
        drained??;
        Ok(status)
    })
}
