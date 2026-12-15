//! 仅读取结构化的凭据标识，禁止将 URL、启动参数和环境变量中的凭据放入对象库。
//! 检测仅决定拒绝，不将命中的字符串写入观测或日志。
use crate::server::metadata::configuration::credential_url;
use std::sync::LazyLock;
use url::Url;

/// 文本字段可能嵌入而非等于 URL，例如启动参数中的下载地址。
pub(in crate::server::metadata::browser) fn has_auth_url(value: &str) -> bool {
    static URLS: LazyLock<regex::Regex> =
        LazyLock::new(|| regex::Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s'"<>]+"#).expect("固定 URL 正则"));
    URLS.find_iter(value).any(|found| url_has_credentials(found.as_str()))
}

// 先调用通用认证 URL 规则，再补充 Chromium 内容常见的键名后缀。
fn url_has_credentials(value: &str) -> bool {
    if credential_url(value) {
        return true;
    }
    let parsed = Url::parse(value);
    parsed.is_ok_and(parsed_has_credentials)
}

// 查询与片段解析会解码键名，以覆盖百分号编码的认证参数。
fn parsed_has_credentials(url: Url) -> bool {
    url.has_host() && (url.query_pairs().any(|(key, _)| credential_key(&key)) || url.fragment().is_some_and(fragment_has_credentials))
}

fn fragment_has_credentials(fragment: &str) -> bool {
    let mut fields = url::form_urlencoded::parse(fragment.as_bytes());
    fields.any(|(key, _)| credential_key(&key))
}

// 从尾部比较，无需保存另一份环境变量名；符号和命名空间不掩盖凭据后缀。
pub(super) fn credential_key(key: &str) -> bool {
    let folded = || key.bytes().rev().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase());
    [
        b"password".as_slice(),
        b"passwd",
        b"secret",
        b"privatekey",
        b"credential",
        b"credentials",
        b"apikey",
        b"token",
        b"authorization",
        b"cookie",
        b"auth",
        b"signature",
        b"sig",
        b"accesskey",
    ]
    .iter()
    .any(|suffix| suffix.iter().rev().copied().eq(folded().take(suffix.len())))
}

pub(super) fn command_secret(value: &str) -> bool {
    value.split_ascii_whitespace().any(secret_word)
}

// 同时覆盖 --token value 和 NAME=value；不解析或执行用户提供的命令。
fn secret_word(word: &str) -> bool {
    let word = word.trim_matches(['\'', '"']);
    let assignment = word.split_once(['=', ':']);
    (word.starts_with('-') && credential_key(word.split_once('=').map_or(word, |(k, _)| k)))
        || assignment.is_some_and(|(key, _)| credential_key(key))
}
