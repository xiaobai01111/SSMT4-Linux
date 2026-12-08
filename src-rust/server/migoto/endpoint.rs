//! 站点和组件只在完整路径段中替换已经过调用方校验的标识。

use super::invalid;
use std::io;
use url::Url;

// 标准端口由 URL 归一化；其余端口、凭据及客户端片段都拒绝。
pub(super) fn clean_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.has_host()
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
}

pub(super) fn endpoint(template: &str, slots: &[(&str, &str)]) -> io::Result<Url> {
    let (authority, path) = template_parts(template).ok_or_else(invalid_template)?;
    // 缺少标识的模板会让不同游戏、标签或附件落到相同地址，必须拒绝。
    let complete = slots.iter().all(|(key, _)| path.split('/').any(|segment| segment == *key));
    if !complete {
        return Err(invalid_template());
    }
    // 先按原始路径段替换再解析，避免 URL 归一化提前吞掉点路径或转义占位符。
    let mut rendered = String::with_capacity(template.len() + slots.iter().map(|(_, value)| value.len()).sum::<usize>());
    rendered.push_str("https://");
    rendered.push_str(authority);
    for segment in path.split('/') {
        rendered.push('/');
        rendered.push_str(substitute(segment, slots)?);
    }
    let url = Url::parse(&rendered).map_err(|_| invalid_template())?;
    clean_https(&url).then_some(url).ok_or_else(invalid_template)
}

fn template_parts(template: &str) -> Option<(&str, &str)> {
    let (authority, path) = template.strip_prefix("https://")?.split_once('/')?;
    let valid = !authority.is_empty() && !authority.contains(['@', '{', '}']) && !template.contains(['\\', '?', '#']);
    valid.then_some((authority, path))
}

fn substitute<'a>(segment: &'a str, slots: &[(&str, &'a str)]) -> io::Result<&'a str> {
    if let Some((_, value)) = slots.iter().find(|(key, _)| segment == *key) {
        return Ok(value);
    }
    // 源配置的字面段不能是点路径或预编码的分隔符。
    let literal = !matches!(segment, "." | "..") && segment.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'));
    literal.then_some(segment).ok_or_else(invalid_template)
}

fn invalid_template() -> io::Error {
    invalid("资源 URL 模板必须使用无凭据的 HTTPS，且占位符必须是完整路径段。")
}
