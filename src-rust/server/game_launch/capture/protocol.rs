//! 游戏监督器的私有帧：游戏输出只能作为 Record 的数据。

use crate::logging::{Event, Level};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::io::{self, BufRead, BufReader, Read};

// 普通 Record 不能提交下面这些独立的启动、终态或设备操作。
#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase", deny_unknown_fields)]
pub(super) enum Frame {
    Start { pid: u32, fields: Map<String, Value> },
    Record { event: Event },
    Launch { event: Event },
    Failed { stage: Stage, category: Option<String> },
    Unavailable,
    Exit { code: Option<i32>, signal: Option<i32>, reason: Option<String> },
    Counts(Counts),
}

// 阶段、设备状态与退出提示都是封闭域，不承载路径或原始错误文本。
#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub(in crate::server::game_launch) enum Stage {
    Preparation,
    Graphics,
    PreScript,
    Registry,
    Spawn,
    PostScript,
}

impl Stage {
    // 人类可读的阶段名不进入监督器协议，避免翻译改变线上枚举值。
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::Preparation => "准备",
            Self::Graphics => "图形环境",
            Self::PreScript => "启动前脚本",
            Self::Registry => "注册表",
            Self::Spawn => "创建进程",
            Self::PostScript => "启动后脚本",
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Counts {
    records: u64,
    discarded: u64,
    // 未显式报告失败时，仍由已收到的管道 EOF 状态判断是否排空。
    #[serde(default)]
    incomplete: bool,
    sources: Option<Sources>,
    pipe_eof: Option<PipeEof>,
    pub(super) raw_output: Option<RawOutput>,
}

impl Counts {
    pub(super) fn discarded(&self) -> u64 {
        self.discarded
    }

    pub(super) fn incomplete(&self) -> bool {
        // 没有管道快照（例如未成功 spawn）不能当作观察到了半开管道。
        self.incomplete || self.pipe_eof.as_ref().is_some_and(|pipes| !pipes.stdout || !pipes.stderr)
    }

    pub(super) fn fields(self) -> Map<String, Value> {
        // 记录的是执行器已转发和舍弃的条数，不是 Rust 写盘的数目。
        let mut fields = Map::from_iter([("forwarded".into(), json!(self.records)), ("discarded".into(), json!(self.discarded))]);
        if let Some(sources) = self.sources {
            fields.insert("sources".into(), json!(sources));
        }
        if let Some(pipe_eof) = self.pipe_eof {
            fields.insert("pipeEof".into(), json!(pipe_eof));
        }
        fields
    }
}

// 没有请求的来源不占状态栏，也不能据此断言该组件不产生输出。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Sources {
    #[serde(skip_serializing_if = "Option::is_none")]
    proton: Option<SourceState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vkd3d: Option<SourceState>,
    #[serde(skip_serializing_if = "Option::is_none")]
    gstreamer: Option<SourceState>,
}

// 未生成与无法判定分开保留，缺少证据不等于已完成采集。
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
enum SourceState {
    Collected,
    NotGenerated,
    UnsupportedPath,
    ReadFailed,
    GenerationUnknown,
}

// stdout 和 stderr 的完整性分别报告，不由某个通道的结束推断另一个。
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PipeEof {
    stdout: bool,
    stderr: bool,
}

// 原始正文不进入帧流；只确认是否超额或未写全。
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawOutput {
    pub(super) truncated: bool,
    pub(super) incomplete: bool,
}

// 包装器只可报告一个实际系统终态，信号与非零码都不是异常归因。
pub(super) fn exit_status(code: Option<i32>, signal: Option<i32>) -> Option<(Level, &'static str, i32)> {
    match (code, signal) {
        (Some(code), None) => Some((if code == 0 { Level::Info } else { Level::Warning }, "exitCode", code)),
        (None, Some(signal @ 1..=64)) => Some((Level::Warning, "signal", signal)),
        _ => None,
    }
}

pub(super) fn exit_reason(value: &str) -> bool {
    // stderr 只补充实际退出结果；已观察到的文本模式不是根因。
    ["missingSharedLibrary", "permissionDenied", "diskFull", "displayUnavailable", "vulkanInitialization"].contains(&value)
}

// 监督器的数值 errno 和执行器的同名字符串通过同一份表白名单化。
const ERRNO: &[(i32, &str)] = &[
    (libc::E2BIG, "E2BIG"),
    (libc::EACCES, "EACCES"),
    (libc::EAGAIN, "EAGAIN"),
    (libc::EBADF, "EBADF"),
    (libc::EBUSY, "EBUSY"),
    (libc::ECHILD, "ECHILD"),
    (libc::EDQUOT, "EDQUOT"),
    (libc::EEXIST, "EEXIST"),
    (libc::EFAULT, "EFAULT"),
    (libc::EFBIG, "EFBIG"),
    (libc::EINTR, "EINTR"),
    (libc::EINVAL, "EINVAL"),
    (libc::EIO, "EIO"),
    (libc::EISDIR, "EISDIR"),
    (libc::ELIBBAD, "ELIBBAD"),
    (libc::ELOOP, "ELOOP"),
    (libc::EMFILE, "EMFILE"),
    (libc::EMLINK, "EMLINK"),
    (libc::ENAMETOOLONG, "ENAMETOOLONG"),
    (libc::ENFILE, "ENFILE"),
    (libc::ENODEV, "ENODEV"),
    (libc::ENOENT, "ENOENT"),
    (libc::ENOEXEC, "ENOEXEC"),
    (libc::ENOMEM, "ENOMEM"),
    (libc::ENOSPC, "ENOSPC"),
    (libc::ENOSYS, "ENOSYS"),
    (libc::ENOTDIR, "ENOTDIR"),
    (libc::ENOTEMPTY, "ENOTEMPTY"),
    (libc::ENOTSUP, "ENOTSUP"),
    (libc::EPERM, "EPERM"),
    (libc::EPIPE, "EPIPE"),
    (libc::EROFS, "EROFS"),
    (libc::ESTALE, "ESTALE"),
    (libc::ETXTBSY, "ETXTBSY"),
    (libc::EXDEV, "EXDEV"),
    (libc::ECANCELED, "ECANCELED"),
    (libc::ESRCH, "ESRCH"),
    (libc::ETIMEDOUT, "ETIMEDOUT"),
];

pub(super) fn public_category(value: &str) -> bool {
    exit_reason(value) || ERRNO.iter().any(|&(_, name)| name == value)
}

pub(in crate::server::game_launch) fn errno(error: &io::Error) -> Option<&'static str> {
    // Rust 自己构造的业务错误没有系统 errno；不从错误信息猜测。
    let number = error.raw_os_error()?;
    ERRNO.iter().find(|&&(code, _)| code == number).map(|&(_, name)| name)
}

pub(in crate::server::game_launch) fn framed_lines(input: impl Read, max: usize, mut visit: impl FnMut(&[u8])) -> io::Result<bool> {
    let mut reader = BufReader::new(input);
    let mut bytes = Vec::with_capacity(4096);
    let mut complete = true;
    loop {
        bytes.clear();
        // 多读一个字节，区分恰好达到上限的完整帧与超过上限的输入。
        let n = reader.by_ref().take(max as u64 + 1).read_until(b'\n', &mut bytes)?;
        if n == 0 {
            return Ok(complete);
        }
        if !bytes.ends_with(b"\n") {
            // 超限时丢完整个帧；之后正常的游戏退出帧仍然有效。
            reader.skip_until(b'\n')?;
        } else if n <= max {
            // 换行仅用于划定帧边界，不交给事件解析器。
            visit(&bytes[..n - 1]);
            continue;
        }
        complete = false;
    }
}
