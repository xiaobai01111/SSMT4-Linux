//! 错误返回仅描述类别和发生阶段，不包含 URL、查询参数或原始响应头。

use super::{
    http_failure::HttpFailure,
    network_error::{IoPhase, NetworkError},
    resolver::DnsFailure,
    retry::RetryWait,
    source::Failure,
};
use std::io;

#[derive(Debug, thiserror::Error)]
pub(in super::super) enum TransferError {
    #[error("下载已停止")]
    Stopped,
    #[error("无效的 HTTP/HTTPS 来源")]
    InvalidUrl,
    #[error("远端表示改变，必须从零重新开始")]
    RestartStream,
    // 只有本地 I/O 保留原始错误；网络错误只使用经过脱敏的类别。
    #[error("分段工人失败（{0}）")]
    Worker(#[source] io::Error),
    // 代理配置或隧道被拒绝时暂停，修正设置后保留已校验的块。
    #[error("{0}")]
    Proxy(&'static str),
    #[error("HTTP 协议错误（{0}）")]
    Redirect(&'static str),
    #[error("HTTP 协议错误（{0}）")]
    Protocol(&'static str),
    #[error("{0}")]
    Http(HttpFailure),
    #[error("{0}")]
    Exhausted(String),
    // 暂停占用的分段组已排空时，这个错误把最早再次派发的时刻交给调度器。
    #[error("{0}")]
    Backoff(RetryWait),
    #[error("可用下载来源耗尽（{0:?}）")]
    SourcesExhausted(Vec<Failure>),
    #[error("{0}")]
    Network(NetworkError),
    #[error("写入暂存文件失败（{0}）")]
    Write(#[source] io::Error),
}

impl TransferError {
    /// 聚合镜像后只要仍有可能恢复的来源，用户就能重开一次尝试；不解析诊断文本。
    pub(in super::super) fn recoverable(&self) -> bool {
        match self {
            Self::Backoff(_) | Self::Exhausted(_) | Self::Proxy(_) => true,
            Self::SourcesExhausted(failures) => failures.iter().any(|f| f.recoverable),
            error => super::retry::temporary(error),
        }
    }

    /// 持久阶段转换也可能在开始写入前报告协作停止。
    pub(super) fn interrupted(&self) -> bool {
        matches!(self, Self::Stopped) || matches!(self, Self::Write(reason) if reason.kind() == io::ErrorKind::Interrupted)
    }

    pub(super) fn request_once(error: ureq::Error, https: bool) -> Self {
        // rustls 的握手及证书不匹配通过 io::ErrorKind::InvalidData 传到 ureq。
        match error {
            ureq::Error::Io(error) if https && error.kind() == io::ErrorKind::InvalidData => Self::tls(),
            ureq::Error::Io(error) => Self::Network(NetworkError::Io(IoPhase::Connection, error.kind())),
            ureq::Error::ConnectProxyFailed(_) => Self::Proxy("下载代理未能建立隧道，请检查代理设置"),
            ureq::Error::ConnectionFailed => Self::Network(NetworkError::Io(IoPhase::Connection, io::ErrorKind::ConnectionRefused)),
            other => Self::response(other),
        }
    }

    pub(super) fn body(error: io::Error) -> Self {
        // ureq 把超时等错误包装在 io::Error 内，转换回来可保留最初的阶段。
        let cause = error.into();
        match cause {
            ureq::Error::Io(error) => Self::read_failure(error.kind()),
            other => Self::response(other),
        }
    }

    /// 记录正文失败，既包括库返回的断流，也包括实际长度检查发现的短读。
    pub(super) fn read_failure(kind: io::ErrorKind) -> Self {
        Self::Network(NetworkError::Io(IoPhase::Body, kind))
    }

    /// 测试 CA 导入和握手失败按同一 TLS 类别上报。
    pub(super) fn tls() -> Self {
        Self::Network(NetworkError::Tls)
    }

    /// 请求与读取共用协议错误的映射，以免底层状态携带不同格式的敏感字段。
    fn response(error: ureq::Error) -> Self {
        match error {
            ureq::Error::Timeout(stage) => Self::Network(NetworkError::Timeout(stage)),
            ureq::Error::Tls(_) | ureq::Error::Rustls(_) | ureq::Error::Pem(_) => Self::tls(),
            ureq::Error::HostNotFound => Self::Network(NetworkError::Dns(DnsFailure::NoAddress)),
            ureq::Error::Other(error) => Self::resolver(error.as_ref()),
            _ => Self::Protocol("HTTP 报文无效或超过协议边界"),
        }
    }

    /// 保留系统解析器提供的结构化错误类型。
    fn resolver(error: &(dyn std::error::Error + 'static)) -> Self {
        error.downcast_ref::<DnsFailure>().map_or(Self::Protocol("网络组件失败"), |kind| Self::Network(NetworkError::Dns(*kind)))
    }
}
