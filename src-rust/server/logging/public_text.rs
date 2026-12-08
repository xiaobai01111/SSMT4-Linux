//! 可见字段只识别凭据，不因普通路径或未认证的地址隐藏诊断。

use super::controls;
use crate::server::metadata::configuration::{credential_key, credential_url};
use regex::Regex;
use std::{borrow::Cow, sync::LazyLock};

pub(super) const HIDDEN: &str = "[REDACTED]";

// 分离式参数和结构化键都可能携带凭据，不能只按文本是否形似 URL 判断。
static KEY: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?:--?(?P<flag>[\w-]+)[\s="']|(?P<key>[\w-]+)["']?\s*[:=：])"#).expect("固定凭据键规则"));
static EXTRA_KEY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)(?:passphrase|pwd|auth|access[_-]?key|credential|signature|signed[_-]?url|session[_-]?id|csrf|jwt|",
        r"(?:auth(?:orization)?|access)[_-]?code|令牌|密码|密钥|签名)$",
    ))
    .expect("固定扩展凭据键规则")
});
// 裸凭据可出现在第三方 stderr 中；没有键名也不能转发到公开日志。
static SECRET_TEXT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?ix)\b(?:gh[pousr]_|github_pat_|(?:AKIA|ASIA))[a-z0-9_]{12,}\b|\beyJ[\w-]+\.[\w-]+\.[\w-]+",
        r"|\bbearer\s+\S+|\bbasic\s+[a-z0-9+/=]{8,}|-----BEGIN\ [^-]*PRIVATE\ KEY-----",
        r"|\b(?:authori[sz]ation|auth|access)\s+code\s*(?:[:=：]|\bis\b|\bwas\b)|\bprivate\s+key\s*[:=：]",
        r"|\b(?:password|passwd|passphrase|token(?:\s+value)?|cookie|secret|authori[sz]ation)\s+(?:is|was)\s+\S",
        r"|\b[a-z][a-z0-9+.-]*%3a(?:/|%2f){2}|(?:/|%2f){2}[^\s/@]+(?:@|%40)",
    ))
    .expect("固定凭据正文规则")
});
static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)[a-z][a-z0-9+.-]*://[^\s'"<>]+"#).expect("固定日志 URL 规则"));

/// 公共诊断正文过滤，不改变业务回执、原始捕获或私有协议。
pub fn public_text(text: &str) -> Cow<'_, str> {
    // 先移除终端序列，再识别被颜色控制码拆开的凭据；普通文本不分配。
    if controls::has_controls(text) {
        let mut clean = text.to_owned();
        controls::strip(&mut clean);
        return if has_credentials(&clean) { Cow::Borrowed(HIDDEN) } else { Cow::Owned(clean) };
    }
    Cow::Borrowed(if has_credentials(text) { HIDDEN } else { text })
}

pub(super) fn scrub_owned(text: &mut String) {
    // 写者已经持有正文，沿用原缓冲区，不把原值留给下一次格式化。
    controls::strip(text);
    if has_credentials(text) {
        text.clear();
        text.push_str(HIDDEN);
    }
}

pub(super) fn has_credentials(text: &str) -> bool {
    SECRET_TEXT.is_match(text)
        || text.contains("://") && URL.find_iter(text).any(|url| credential_url(url.as_str()))
        || KEY.captures_iter(text).any(|found| {
            let field = found.name("flag").or_else(|| found.name("key")).expect("一个凭据键捕获");
            credential_key(field.as_str()) || EXTRA_KEY.is_match(field.as_str())
        })
}
