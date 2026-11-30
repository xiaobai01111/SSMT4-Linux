//! 发布详情、校验文件和 GitLab HEAD 都保留 HTTP 类型，以区别本地清单或磁盘失败。

use crate::server::http::{RateLimit, metadata_config, temporary_socket, temporary_status};
use std::io;
use ureq::{
    Agent, Error,
    config::Config,
    http::Uri,
    unversioned::{
        resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver},
        transport::{DefaultConnector, NextTimeout},
    },
};

pub(super) fn agent() -> Agent {
    Agent::with_parts(metadata_config(), DefaultConnector::default(), MetadataResolver)
}

#[derive(Debug)]
struct MetadataResolver;

impl Resolver for MetadataResolver {
    fn resolve(&self, uri: &Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, Error> {
        // std 把 getaddrinfo 的 EAI 结果放入无 errno 的 io::Error；
        // 只在解析器内部补回 DNS 类型。
        // EAI_SYSTEM 有原始 errno，仍然按套接字错误分类，不把本地资源耗尽变成网络暂停。
        DefaultResolver::default().resolve(uri, config, timeout).map_err(|error| match error {
            Error::Io(reason) if reason.raw_os_error().is_none() => Error::HostNotFound,
            other => other,
        })
    }
}

// 只暴露白名单类别和系统错误种类，
// 不把可能带 URL、凭据或原始响应的 io::Error 写入账本。
#[derive(Debug, thiserror::Error)]
pub(in crate::server::proton) enum Temporary {
    #[error("{0}失败")]
    Stage(&'static str),
    #[error("{0}超时")]
    Timeout(&'static str),
    #[error("HTTP 状态 {0}")]
    Status(u16),
    #[error("{0}")]
    RateLimit(String),
    #[error("网络 I/O 失败（{0}）")]
    Socket(io::ErrorKind),
}

pub(in crate::server::proton) fn temporary(error: &io::Error) -> Option<Temporary> {
    // 裸 io::Error 可能来自 SQLite、工作目录或摘要，
    // 不得按其 kind 或诊断文字猜网络异常。
    match error.get_ref()?.downcast_ref::<Error>()? {
        Error::ConnectionFailed => Some(Temporary::Stage("连接")),
        Error::HostNotFound => Some(Temporary::Stage("域名解析")),
        Error::Timeout(stage) => Some(Temporary::Timeout(crate::server::http::timeout_stage(*stage))),
        Error::StatusCode(status) if temporary_status(*status) => Some(Temporary::Status(*status)),
        Error::Io(reason) => retry_io(reason),
        _ => None,
    }
}

// 限流等待时间来自共享 HTTP 层，其他错误仍只允许公开套接字类别。
fn retry_io(reason: &io::Error) -> Option<Temporary> {
    if let Some(limit) = reason.get_ref().and_then(|e| e.downcast_ref::<RateLimit>()) {
        return Some(Temporary::RateLimit(limit.to_string()));
    }
    temporary_socket(reason.kind()).then_some(Temporary::Socket(reason.kind()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_retry_requires_a_recoverable_http_cause() {
        use io::ErrorKind::{ConnectionReset, InvalidData, UnexpectedEof};
        for cause in [Error::StatusCode(429), Error::StatusCode(503), Error::HostNotFound, Error::Io(ConnectionReset.into())] {
            assert!(temporary(&io::Error::other(cause)).is_some());
        }
        // TLS 的 InvalidData、超长正文及真实证书拒绝都不能靠重试解决。
        for cause in [Error::Io(InvalidData.into()), Error::Tls("certificate"), Error::StatusCode(403), Error::StatusCode(404)] {
            assert!(temporary(&io::Error::other(cause)).is_none());
        }
        let private = io::Error::new(UnexpectedEof, "https://private.example/?token=secret");
        let cause = temporary(&io::Error::other(Error::Io(private))).unwrap();
        assert_eq!(cause.to_string(), format!("网络 I/O 失败（{UnexpectedEof}）"));
        assert!(temporary(&UnexpectedEof.into()).is_none());
    }
}
