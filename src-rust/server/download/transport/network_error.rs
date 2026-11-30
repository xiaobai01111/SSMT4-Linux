//! 网络传输失败保留环节和底层错误类别，任务可依据该信息决定是否重试。

use super::resolver::DnsFailure;
use std::{fmt, io};

/// 网络失败与本地写失败分开，调用者可在后续阶段维护有界的重试策略。
#[derive(Debug)]
pub(in super::super) enum NetworkError {
    Timeout(ureq::Timeout),
    Dns(DnsFailure),
    Io(IoPhase, io::ErrorKind),
    Tls,
}

/// 同一系统 I/O 错误在打开响应和消费正文时对应不同步骤。
#[derive(Debug)]
pub(in super::super) enum IoPhase {
    Connection,
    Body,
}

impl IoPhase {
    fn failure(&self, kind: io::ErrorKind, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let stage = match self {
            Self::Connection => "连接",
            Self::Body => "读取正文",
        };
        if kind == io::ErrorKind::TimedOut { write!(f, "{stage}超时") } else { write!(f, "{stage}失败（{kind}）") }
    }
}

/// 正文和连接超时之外保留证书、系统解析和 I/O 的具体分类。
impl fmt::Display for NetworkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout(stage) => write!(f, "{}超时", crate::server::http::timeout_stage(*stage)),
            Self::Dns(reason) => reason.fmt(f),
            Self::Io(phase, kind) => phase.failure(*kind, f),
            Self::Tls => f.write_str("TLS 握手或证书验证失败"),
        }
    }
}
