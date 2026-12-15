//! HTTP 客户端管理连接池、受信证书和逐跳重定向，正文表达由调用方验证。

use super::super::{Limits, proxy::Routes};
use super::span::Span;
use super::{Stop, TransferError, check_stop, deadline};
use std::time::Duration;
use ureq::{
    Agent, Body,
    config::Config,
    http::{Response, StatusCode, header},
    tls::{RootCerts, TlsConfig},
};
use url::Url;

const MAX_REDIRECTS: usize = 10;

// 业务类别来自持久的成员归属；同一个 URL 在不同业务中可能有不同的信任要求。
#[derive(Clone, Copy)]
enum SourcePolicy {
    Public,
    Game,
    Migoto,
    Launcher,
}

#[derive(Clone)]
/// 每个任务可共享同一连接池，任务的停止条件仍随请求传入。
pub(in super::super) struct Client {
    agent: Agent,
    routes: Routes,
    policy: SourcePolicy,
    pub(super) timeout: Duration,
}

impl Client {
    /// 测试夹具和生产配置共用默认超时。
    #[cfg(test)]
    pub(in super::super) fn new() -> Result<Self, TransferError> {
        Ok(Self::configured(Limits::default()))
    }

    #[cfg(test)]
    pub(in super::super) fn configured(limits: Limits) -> Self {
        Self::with_proxy(limits, "direct")
    }

    pub(in super::super) fn with_proxy(limits: Limits, proxy: &str) -> Self {
        Self::with_roots(RootCerts::WebPki, limits.network_timeout_seconds, Routes::new(proxy))
    }

    /// 测试信任根只在该测试客户端内有效。
    #[cfg(test)]
    pub(in super::super) fn with_ca(pem: &[u8]) -> Result<Self, TransferError> {
        let ca = ureq::tls::Certificate::from_pem(pem).map_err(|_| TransferError::tls())?;
        Ok(Self::with_roots(RootCerts::new_with_certs(&[ca]), Limits::default().network_timeout_seconds, Routes::new("direct")))
    }

    // 单独配置请求头、握手和正文读取，整文件没有固定下载时限。
    fn with_roots(roots: RootCerts, seconds: u16, routes: Routes) -> Self {
        let timeout = Duration::from_secs(u64::from(seconds));
        let config = Config::builder()
            // 不使用库的单一全局代理，每次发出请求时按目标地址选择。
            .proxy(None)
            // 逐跳重定向由本客户端处理，不能绕过私有成员的来源约束。
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_resolve(Some(timeout))
            .timeout_connect(Some(timeout))
            .timeout_send_request(Some(timeout))
            .timeout_recv_response(Some(timeout))
            .tls_config(TlsConfig::builder().root_certs(roots).build())
            .build();
        Self { agent: super::bounded_http_agent(config), routes, policy: SourcePolicy::Public, timeout }
    }

    // 只改变本次工人的来源策略，不修改其他任务共享的客户端。
    pub(in super::super) fn member(&self, migoto: bool) -> Self {
        Self { policy: if migoto { SourcePolicy::Migoto } else { SourcePolicy::Game }, ..self.clone() }
    }

    pub(in super::super) fn launcher_installer(&self) -> Self {
        Self { policy: SourcePolicy::Launcher, ..self.clone() }
    }

    pub(super) fn open_stream(&self, source: Url, stop: &Stop<'_>) -> Result<(Url, Response<Body>), TransferError> {
        if !matches!(self.policy, SourcePolicy::Launcher) {
            return self.open_url(source, None, stop);
        }
        let (effective, response) = self.open_url(source.clone(), None, stop)?;
        if effective != source && matches!(response.status().as_u16(), 401 | 403) {
            // 临时下载授权可能已经失效；只重取固定入口，不重发已被拒绝的签名地址。
            drop(response);
            return self.open_url(source, None, stop);
        }
        Ok((effective, response))
    }

    /// 探测可随 URL 跳转；
    /// 附带 If-Range 的请求固定在已确认的最终 URL。
    pub(super) fn open_url(
        &self,
        mut url: Url,
        request: Option<RangeRequest<'_>>,
        stop: &Stop<'_>,
    ) -> Result<(Url, Response<Body>), TransferError> {
        for _ in 0..MAX_REDIRECTS {
            let response = self.request_once(&url, request, stop)?;
            if !redirects(response.status()) || request.is_some_and(|range| !range.follow_redirects) {
                return Ok((url, response));
            }
            url = redirected(&url, &response)?;
        }
        // 第十次跳转后允许这个请求完成，禁止产生第十一次跳转。
        let response = self.request_once(&url, request, stop)?;
        if redirects(response.status()) {
            return Err(TransferError::Redirect("超过跳转次数上限"));
        }
        Ok((url, response))
    }

    fn request_once(&self, url: &Url, range: Option<RangeRequest<'_>>, stop: &Stop<'_>) -> Result<Response<Body>, TransferError> {
        // 重定向和复用连接也必须先通过相同的源检查。
        check_stop(stop)?;
        self.policy.check(url)?;
        let proxy = self.routes.for_url(url)?;
        // 每跳另留八秒给 DNS、握手及收头之间的切换，不给整个正文计时。
        let response = deadline::during(self.timeout + Duration::from_secs(8), stop, || {
            let request = self.agent.get(url.as_str()).config().proxy(proxy).build();
            // 范围和摘要都针对原始表示，不能让服务器改用压缩编码。
            let request = request.header(header::ACCEPT_ENCODING, "identity");
            match range {
                Some(range) => range.apply(request).call(),
                None => request.call(),
            }
        });
        // 在返回前复查停止标志，避免超时与取消竞争时交付迟到的响应。
        check_stop(stop)?;
        response.map_err(|cause| TransferError::request_once(cause, url.scheme() == "https"))
    }
}

impl SourcePolicy {
    fn check(self, url: &Url) -> Result<(), TransferError> {
        match self {
            Self::Public => Ok(()),
            Self::Game => check_game_hop(url),
            Self::Migoto | Self::Launcher if url.scheme() == "https" => Ok(()),
            Self::Migoto => Err(TransferError::Redirect("导入器附件仅允许 HTTPS")),
            Self::Launcher => Err(TransferError::Redirect("启动器安装包仅允许 HTTPS")),
        }
    }
}

// 每一跳（包括从断点恢复的最终地址）都要先检查，再进入 DNS 和连接池。
fn check_game_hop(url: &Url) -> Result<(), TransferError> {
    if url.scheme() == "https" {
        return Ok(());
    }
    // 不解析 localhost 或其他域名，
    // 在任何解析器与代理介入前完成约束。
    let local = match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback(),
        Some(url::Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    };
    if !local {
        return Err(TransferError::Redirect("明文游戏来源须为字面回环地址"));
    }
    Ok(())
}

/// Span 已由调用方验证；只有确认同一表示后才发送 If-Range。
#[derive(Clone, Copy)]
pub(super) struct RangeRequest<'a> {
    pub(super) span: Span,
    pub(super) etag: Option<&'a str>,
    pub(super) follow_redirects: bool,
}

impl RangeRequest<'_> {
    fn apply(self, request: ureq::RequestBuilder<ureq::typestate::WithoutBody>) -> ureq::RequestBuilder<ureq::typestate::WithoutBody> {
        let request = request.header(header::RANGE, self.span.header());
        match self.etag {
            Some(etag) => request.header(header::IF_RANGE, etag),
            None => request,
        }
    }
}

pub(super) fn parse_source(source: &str) -> Result<Url, TransferError> {
    let url = Url::parse(source).map_err(|_| TransferError::InvalidUrl)?;
    checked(url)
}

/// 拒绝 URL 内证书用户信息，避免在跳转时隐式发送凭据。
fn checked(mut url: Url) -> Result<Url, TransferError> {
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return Err(TransferError::InvalidUrl);
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(TransferError::InvalidUrl);
    }
    // 片段不会进入 HTTP 请求，也不能作为表示身份的一部分。
    url.set_fragment(None);
    Ok(url)
}

fn redirects(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

fn redirected(previous: &Url, response: &Response<Body>) -> Result<Url, TransferError> {
    let location = super::response::unique(response.headers(), header::LOCATION)?
        .filter(|location| !location.is_empty())
        .ok_or(TransferError::Redirect("缺少有效 Location"))?;
    let next =
        previous.join(location).ok().and_then(|url| checked(url).ok()).ok_or(TransferError::Redirect("Location 无有效 HTTP/HTTPS URL"))?;
    // 协议升级可接受，降级会丢失最初 HTTPS 源的服务器身份保证。
    if previous.scheme() == "https" && next.scheme() != "https" {
        return Err(TransferError::Redirect("拒绝 HTTPS 降级"));
    }
    Ok(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn migoto_forbids_plaintext_even_on_game_loopback() -> Result<(), TransferError> {
        let loopback = parse_source("http://127.0.0.1/archive.zip")?;
        let official = parse_source("https://github.com/example/archive.zip")?;
        assert!(SourcePolicy::Public.check(&loopback).is_ok());
        assert!(SourcePolicy::Game.check(&loopback).is_ok());
        assert!(SourcePolicy::Migoto.check(&loopback).is_err());
        assert!(SourcePolicy::Migoto.check(&official).is_ok());
        Ok(())
    }
}
