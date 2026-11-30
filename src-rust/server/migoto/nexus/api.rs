//! v3 元数据请求只发往官方来源；网站许可和 CDN 签名不进入错误链。
//! HTTP 状态由调用方解释，重定向不会由客户端自动跟随。

use super::{config::api_origin, invalid};
use crate::server::{
    download::{bounded_http_agent, bounded_http_io},
    http,
};
use serde::{
    Deserialize, Deserializer,
    de::{self, DeserializeOwned, Visitor},
};
use std::{fmt, io, time::Duration};
use ureq::{
    Agent, AsSendBody, Body,
    http::{Request, Response, StatusCode, header::HeaderValue, request::Builder},
};
use url::Url;

// API 与 CDN 使用相同的连接预算，但分开创建代理和连接池。
pub(super) fn client(seconds: u64) -> Agent {
    bounded_http_agent(
        Agent::config_builder()
            .https_only(true)
            .max_redirects(0)
            .http_status_as_error(false)
            .user_agent(concat!("SSMT4-Linux/", env!("SSMT4_VERSION")))
            .timeout_global(Some(Duration::from_secs(seconds)))
            .build(),
    )
}

pub(super) fn api_request(url: &Url, token: Option<&str>) -> io::Result<Builder> {
    // 即使资源清单已经校验过，携带密钥前仍按实际请求地址复核来源。
    if !api_origin(url) {
        return Err(invalid("Nexus Mods API 请求目标不受信任。"));
    }
    let mut builder = Request::builder().uri(url.as_str()).header("accept", "application/json");
    if let Some(token) = token {
        builder = builder.header("apikey", key_header(token)?);
    }
    Ok(builder)
}

fn key_header(token: &str) -> io::Result<HeaderValue> {
    let mut value =
        HeaderValue::from_str(token).ok().filter(|value| !value.is_empty()).ok_or_else(|| invalid("Nexus Mods API 密钥格式无效。"))?;
    // 标记真实的 HTTP 头值，而不是复制到未标记的临时字符串。
    value.set_sensitive(true);
    Ok(value)
}

pub(super) fn transport(error: ureq::Error) -> io::Error {
    // 只保留底层错误类别；原始错误可能含完整请求 URI。
    io::Error::new(error.into_io().kind(), "无法连接 Nexus Mods 服务器。")
}

pub(super) fn exchange(client: &Agent, builder: Builder, body: impl AsSendBody) -> io::Result<Response<Body>> {
    let request = builder.body(body).map_err(|_| invalid("无法生成 Nexus Mods API 请求。"))?;
    bounded_http_io(|| client.run(request)).map_err(transport)
}

#[derive(Deserialize)]
struct Data<T> {
    data: T,
}

// 搜索需要完整信封读取分页；其余接口只消费 data。
pub(super) fn decode_json<T: DeserializeOwned>(mut response: Response<Body>) -> io::Result<T> {
    check_status(response.status())?;
    // JSON 预算独立于附件；不要把上游原文或底层传输细节带回调用方。
    let bytes = bounded_http_io(|| http::read_body(response.body_mut(), 4 * 1024 * 1024))
        .map_err(|error| io::Error::new(error.kind(), "无法读取 Nexus Mods API 响应。"))?;
    serde_json::from_slice(&bytes).map_err(|_| invalid("Nexus Mods API 响应格式不符。"))
}

fn check_status(status: StatusCode) -> io::Result<()> {
    match status.as_u16() {
        200 => Ok(()),
        401 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "Nexus Mods API 密钥无效或尚未设置。")),
        403 | 451 => Err(io::Error::new(io::ErrorKind::PermissionDenied, "Nexus Mods 未授权访问此内容。")),
        404 => Err(io::Error::new(io::ErrorKind::NotFound, "Nexus Mods 未找到此内容。")),
        status => Err(invalid(format!("Nexus Mods API 未返回完整数据（HTTP {status}）。"))),
    }
}

pub(super) fn decode_data<T: DeserializeOwned>(response: Response<Body>) -> io::Result<T> {
    Ok(decode_json::<Data<T>>(response)?.data)
}

pub(super) fn get<T: DeserializeOwned>(client: &Agent, url: &Url, token: &str) -> io::Result<T> {
    let response = exchange(client, api_request(url, Some(token))?, ())?;
    decode_data(response)
}

// v3 使用字符串编码 ID；拒绝空串、零、前导加号及无符号 64 位溢出。
pub(super) fn decimal<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u64, D::Error> {
    struct Decimal;
    impl Visitor<'_> for Decimal {
        type Value = u64;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a positive decimal ID string")
        }

        fn visit_str<E: de::Error>(self, value: &str) -> Result<u64, E> {
            let starts_with_digit = value.as_bytes().first().is_some_and(u8::is_ascii_digit);
            value.parse::<u64>().ok().filter(|&id| id > 0 && starts_with_digit).ok_or_else(|| E::custom("invalid Nexus Mods ID"))
        }
    }
    deserializer.deserialize_str(Decimal)
}
