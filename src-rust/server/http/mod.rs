//! 发布元数据和来源清单使用短时 HTTPS 请求，正文大小由各自的格式决定。

mod conditional;
pub(super) use conditional::field;
mod rate_limit;
pub(super) use rate_limit::RateLimit;

use std::{
    io::{self, Read},
    time::Duration,
};
use ureq::{
    Agent, Body, RequestExt, ResponseExt, SendBody,
    config::{Config, RedirectAuthHeaders},
    http::{
        Request, Response,
        header::{AUTHORIZATION, HeaderValue},
    },
    middleware::{Middleware, MiddlewareNext},
};

pub(super) fn agent() -> Agent {
    metadata_config().into()
}

// 发布详情需要标注系统解析失败；
// 自定义解析器也必须沿用短时 HTTPS 限制。
pub(super) fn metadata_config() -> Config {
    with_deadline(Duration::from_secs(12), github_auth)
}

// 固定提交中的单个游戏文件可达 32 MiB，
// 不能用短元数据查询的总时限截断正常传输。
pub(super) fn resource_agent() -> Agent {
    with_deadline(Duration::from_secs(300), github_auth).into()
}

fn with_deadline(deadline: Duration, auth: impl Middleware) -> Config {
    // 即使正文预算较长，连接或等待响应头也不能一直占住资源锁。
    Config::builder()
        .https_only(true)
        .redirect_auth_headers(RedirectAuthHeaders::Never)
        .middleware(auth)
        .user_agent("SSMT4-Linux")
        .timeout_connect(Some(Duration::from_secs(12)))
        .timeout_recv_response(Some(Duration::from_secs(12)))
        .timeout_global(Some(deadline))
        .build()
}

fn github_auth(mut req: Request<SendBody>, next: MiddlewareNext) -> Result<Response<Body>, ureq::Error> {
    if !github_api(req.uri()) {
        return next.handle(req);
    }
    if req.extensions().get::<conditional::Authorized>().is_none() {
        authorize(&mut req, super::config::github_token::load)?;
    }
    let key = rate_limit::key(req.headers().get(AUTHORIZATION));
    let db = super::database::for_user()?;
    let connection = db.read_connection().map_err(io::Error::other)?;
    rate_limit::check(connection, &key)?;
    // 只在官方 API 请求保留错误响应，以便在 ureq 丢弃响应头之前读取重试时间。
    let request = req.middleware_config().expect("处于 ureq 中间件").http_status_as_error(false).build();
    let mut response = next.handle(request)?;
    // CDN 跳转后的 403 属于附件主机，不能冻结 API 配额。
    if github_api(response.get_uri()) {
        rate_limit::observe(connection, &key, &mut response)?;
    }
    let status = response.status();
    if status.is_client_error() || status.is_server_error() {
        return Err(ureq::Error::StatusCode(status.as_u16()));
    }
    Ok(response)
}

// 只在 GitHub API 的标准 HTTPS 端口读取凭据。
// 重定向后的请求由客户端移除 Authorization。
fn github_api(uri: &ureq::http::Uri) -> bool {
    let official = uri
        .authority()
        .is_some_and(|a| a.as_str().eq_ignore_ascii_case("api.github.com") || a.as_str().eq_ignore_ascii_case("api.github.com:443"));
    uri.scheme_str() == Some("https") && official
}

// 固定本轮预览使用的凭据，使缓存身份和实际查询文件树、清单的身份始终相同。
pub(super) fn preview_client(urls: [&str; 3]) -> io::Result<(Agent, String)> {
    let api = urls.iter().filter_map(|url| url.parse::<ureq::http::Uri>().ok()).find(github_api);
    let Some(uri) = api else {
        return Ok((resource_agent(), "public".to_owned()));
    };
    let mut request = Request::get(uri).body(()).map_err(io::Error::other)?;
    authorize(&mut request, super::config::github_token::load)?;
    let auth = request.headers_mut().remove(AUTHORIZATION);
    let identity = rate_limit::key(auth.as_ref());
    let config = with_deadline(Duration::from_secs(300), move |mut req: Request<SendBody>, next: MiddlewareNext| {
        // 同一预览可跨 API 和原始文件 CDN，凭据快照也只能用于标准的 GitHub API 地址。
        if github_api(req.uri()) {
            if let Some(value) = &auth {
                req.headers_mut().insert(AUTHORIZATION, value.clone());
            }
            req.extensions_mut().insert(conditional::Authorized);
        }
        github_auth(req, next)
    });
    Ok((config.into(), identity))
}

// 凭据提供方只在请求目标属于 GitHub API 时才会被调用。
fn authorize<T>(req: &mut Request<T>, load: impl FnOnce() -> io::Result<Option<String>>) -> io::Result<()> {
    if github_api(req.uri())
        && let Some(token) = load()?
    {
        let mut header = HeaderValue::from_str(&format!("Bearer {token}")).map_err(io::Error::other)?;
        // HTTP 调试输出按敏感字段处理，避免将 Authorization 的值打印到日志。
        header.set_sensitive(true);
        req.headers_mut().insert(AUTHORIZATION, header);
    }
    Ok(())
}

// 只接受明确的限流、超时和临时服务错误，其他 HTTP 拒绝不能靠继续下载解决。
pub(super) fn temporary_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

// 只在套接字边界使用，不能将同种本地文件错误（尤其是 UnexpectedEof）解释为断网。
pub(super) fn temporary_socket(kind: io::ErrorKind) -> bool {
    use io::ErrorKind::*;
    [
        ConnectionRefused,
        ConnectionAborted,
        ConnectionReset,
        HostUnreachable,
        NetworkUnreachable,
        NetworkDown,
        BrokenPipe,
        Interrupted,
        TimedOut,
        UnexpectedEof,
    ]
    .contains(&kind)
}

// 仅从 HTTP 库的超时枚举取诊断；
// 单跳总预算可能先耗尽，不能伪称某个 DNS 或连接失败。
pub(super) fn timeout_stage(stage: ureq::Timeout) -> &'static str {
    use ureq::Timeout::*;
    match stage {
        Resolve => "域名解析",
        Connect => "连接",
        PerCall => "单次请求",
        Global => "请求总时限",
        exchange => exchange_stage(exchange),
    }
}

// 区分发请求、等响应头与读正文，便于判断停在首字节前还是传输途中。
fn exchange_stage(stage: ureq::Timeout) -> &'static str {
    use ureq::Timeout::*;
    match stage {
        SendRequest | SendBody => "发送请求",
        Await100 | RecvResponse => "等待响应头",
        RecvBody => "读取正文",
        _ => "网络等待",
    }
}

pub(super) fn read_body(body: &mut Body, limit: u64) -> io::Result<Vec<u8>> {
    // 多探测一个字节，以便区分刚好达到声明大小的图像与真正的超限响应。
    let mut bytes = Vec::new();
    body.as_reader().take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > limit {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "HTTP 响应超过字节限制"));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn github_credentials_are_optional_and_scoped_to_the_api_origin() -> io::Result<()> {
        for agent in [agent(), resource_agent()] {
            assert_eq!(agent.config().redirect_auth_headers(), RedirectAuthHeaders::Never);
        }
        for url in ["https://api.github.com/repos/a/b", "https://API.GITHUB.COM:443/"] {
            let mut req = Request::get(url).body(()).unwrap();
            authorize(&mut req, || Ok(None))?;
            assert!(!req.headers().contains_key(AUTHORIZATION));
            authorize(&mut req, || Ok(Some("example_token".into())))?;
            let header = &req.headers()[AUTHORIZATION];
            assert_eq!(header, "Bearer example_token");
            assert!(header.is_sensitive());
        }
        // 镜像、附件 CDN、非标准端口和带用户信息的 URL 都不应触发凭据读取。
        for url in [
            "http://api.github.com",
            "https://api.github.com:8443",
            "https://api.github.com.example",
            "https://user@api.github.com",
            "https://github.com",
            "https://raw.githubusercontent.com",
            "https://gitlab.com",
        ] {
            let mut req = Request::get(url).body(()).unwrap();
            authorize(&mut req, || panic!("向其他来源读取令牌"))?;
            assert!(!req.headers().contains_key(AUTHORIZATION));
        }
        Ok(())
    }

    #[test]
    fn accepts_exact_size_and_rejects_one_extra_byte() -> io::Result<()> {
        // 游戏数据以交付单声明的精确大小作为预算，空文件也允许读到 EOF。
        let body = || Body::builder().data(b"art".to_vec());
        assert_eq!(read_body(&mut body(), 3)?, b"art");
        assert!(read_body(&mut body(), 2).is_err());
        assert!(read_body(&mut Body::builder().data(Vec::new()), 0)?.is_empty());
        Ok(())
    }
}
