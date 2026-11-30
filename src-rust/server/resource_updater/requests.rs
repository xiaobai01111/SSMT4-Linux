//! 资源源只执行可重放的 GET。重试范围同时覆盖建立连接、读正文和解析截断的元数据。

use crate::server::http::read_body;
use serde::de::DeserializeOwned;
use std::{io, thread, time::Duration};
use ureq::{Agent, Body, Error, http::Response};

/// HTTP 状态码和传输错误分开归类，普通 404 保留服务端错误。
fn network(error: Error) -> io::Error {
    // 保留底层 EOF、连接复位等类别；权限、证书和永久状态码直接返回给用户。
    let kind = match &error {
        Error::Io(_) => return error.into_io(),
        Error::Timeout(_) => io::ErrorKind::TimedOut,
        Error::ConnectionFailed | Error::HostNotFound => io::ErrorKind::NotConnected,
        Error::StatusCode(408 | 429 | 500 | 502 | 503 | 504) => io::ErrorKind::WouldBlock,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

// 只重试幂等读取可恢复的传输状态，HTTP 客户端仍执行原有 TLS 校验。
fn temporary(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::*;
    matches!(
        kind,
        UnexpectedEof
            | ConnectionAborted
            | ConnectionReset
            | ConnectionRefused
            | NotConnected
            | BrokenPipe
            | TimedOut
            | Interrupted
            | WouldBlock
            | NetworkUnreachable
            | HostUnreachable
    )
}

/// 错误回执携带具体提交或文件，对永久失败不额外访问镜像。
fn retry<T>(label: &str, mut attempt: impl FnMut() -> io::Result<T>, pause: impl Fn(u64)) -> io::Result<T> {
    // 首次失败后 250 ms、750 ms 再取同一个 URL；每次重新创建请求并丢弃半份正文。
    for delay in [250, 750] {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) if temporary(error.kind()) => pause(delay),
            Err(error) => return Err(io::Error::new(error.kind(), format!("{label}：{error}"))),
        }
    }
    // 最后一次错误仍保存原 I/O 类别供上层判断。
    attempt().map_err(|error| io::Error::new(error.kind(), format!("{label}（已尝试 3 次）：{error}")))
}

/// 一个阶段绑定同一个 HTTPS 地址。诊断标签由调用者给定，不暴露来源 URL 的查询参数。
pub(super) struct Endpoint<'a> {
    client: &'a Agent,
    url: &'a str,
    label: &'a str,
}

impl<'a> Endpoint<'a> {
    pub fn new(client: &'a Agent, url: &'a str, label: &'a str) -> Self {
        Self { client, url, label }
    }

    // 重新发起 GET 时保留 Range，在已有新提交的情况下也只访问原固定提交。
    pub fn receive<T>(&self, range: Option<&str>, consume: impl Fn(&mut Response<Body>) -> io::Result<T>) -> io::Result<T> {
        let attempt = || {
            let mut request = self.client.get(self.url);
            if let Some(value) = range {
                request = request.header("Range", value);
            }
            let mut response = request.call().map_err(network)?;
            consume(&mut response)
        };
        retry(self.label, attempt, |ms| thread::sleep(Duration::from_millis(ms)))
    }

    // 分支头仍有同样的传输重试预算，条件请求共用程序发布查询的校验规则。
    pub fn field(&self, pointer: &str) -> io::Result<String> {
        let attempt = || crate::server::http::field(self.client, self.url, pointer).map_err(network);
        retry(self.label, attempt, |ms| thread::sleep(Duration::from_millis(ms)))
    }

    pub fn json<T: DeserializeOwned>(&self, limit: u64) -> io::Result<T> {
        // 在同一次尝试内解析 JSON，响应末尾被截断时也能从第一字节重读。
        self.receive(None, |response| Ok(serde_json::from_slice(&read_body(response.body_mut(), limit)?)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_eof_but_preserves_permanent_failure() {
        // 一次未完成的 HTTP 响应不能被当作整个仓库无更新。
        let mut calls = 0;
        let fetch = || {
            calls += 1;
            if calls == 1 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            Ok("完整正文")
        };
        assert_eq!(retry("文件", fetch, |_| {}).unwrap(), "完整正文");
        assert_eq!(calls, 2);
        // 格式错误与权限错误不消耗重试预算，连续的网络错误须报告最后失败的阶段。
        let fail = || Err::<(), _>(io::Error::from(io::ErrorKind::InvalidData));
        assert!(retry("仓库树", fail, |_| panic!("多余重试")).unwrap_err().to_string().contains("仓库树"));
        let eof = || Err::<(), _>(io::Error::from(io::ErrorKind::UnexpectedEof));
        assert!(retry("提交查询", eof, |_| {}).unwrap_err().to_string().contains("3 次"));
    }
}
