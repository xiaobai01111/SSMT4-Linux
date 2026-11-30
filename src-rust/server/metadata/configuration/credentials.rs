//! 配置与资源用同一凭据判定；只归档字段角色，不归档密钥或已认证地址。

// 后缀按 ASCII 字母数字匹配，以覆盖 GITHUB_TOKEN、api-key 和扩展配置键。
pub(in crate::server) fn credential_key(key: &str) -> bool {
    ["password", "passwd", "secret", "privatekey", "credentials", "apikey", "token", "authorization", "cookie"].iter().any(|suffix| {
        let mut key = key.bytes().rev().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_lowercase());
        suffix.bytes().rev().all(|b| key.next() == Some(b))
    })
}

fn auth_parameter(key: &str) -> bool {
    credential_key(key)
        || [
            "key",
            "auth",
            "sig",
            "signature",
            "jwt",
            "bearer",
            "session",
            "sessionid",
            "awsaccesskeyid",
            "x-amz-credential",
            "x-goog-credential",
        ]
        .iter()
        .any(|name| key.eq_ignore_ascii_case(name))
}

// URL 查询和片段都可能携带已编码凭据，使用 URL 解码器判断参数名。
fn has_auth_parameter(url: &url::Url) -> bool {
    url.query_pairs().any(|(key, _)| auth_parameter(&key))
        || url.fragment().is_some_and(|part| {
            let mut parameters = url::form_urlencoded::parse(part.as_bytes());
            parameters.any(|(key, _)| auth_parameter(&key))
        })
}

pub(in crate::server) fn credential_url(value: &str) -> bool {
    // 普通文本不一定是 URL。只有成功解析且有主机的地址才检查认证信息。
    let Ok(url) = url::Url::parse(value) else { return false };
    url.has_host() && (!url.username().is_empty() || url.password().is_some() || has_auth_parameter(&url))
}

fn command_field(key: &str) -> bool {
    ["command", "args", "arguments", "script", "env", "environment"].iter().any(|suffix| {
        let ending = key.get(key.len().saturating_sub(suffix.len())..);
        ending.is_some_and(|key| key.eq_ignore_ascii_case(suffix))
    })
}

// 不求解或执行 shell 语法；发现凭据参数时排除整段，避免留下可逆的片段。
fn private_word(word: &str) -> bool {
    let word = word.trim_matches(['\'', '"']);
    credential_url(word)
        || word.split_once(['=', ':']).is_some_and(|(name, value)| credential_key(name) || credential_url(value.trim_matches(['\'', '"'])))
        || (word.starts_with('-') && credential_key(word))
}

pub(in crate::server) fn private_field(key: &str, value: &str) -> bool {
    credential_key(key) || credential_url(value) || command_field(key) && value.split_ascii_whitespace().any(private_word)
}
