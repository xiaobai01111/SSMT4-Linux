//! 签名包的验签参数只从安装包读取，缓存的是经过格式检查的信任设置。

use super::{ResourceVersion, decode, invalid};
use crate::server::filesystem::runtime::release::bundled_policy;
use serde::{Deserialize, Deserializer};
use std::{io, sync::LazyLock};

#[derive(Deserialize)]
pub(super) struct Document {
    // 同一个随包 TOML 也含更新器和桥接器策略，签名包只读取自己的表。
    signed_packages: Policy,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Policy {
    #[serde(deserialize_with = "public_key")]
    pub(super) public_key: [u8; 32],
    pub(super) signature_header: String,
    pub(super) signature_domain: String,
    pub(super) first_signed_version: ResourceVersion,
    pub(super) native_release_tag_prefix: String,
}

fn public_key<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 32], D::Error> {
    // 公钥按 Ed25519 原始格式读取，拒绝缺失或截断的固定宽度值。
    let encoded = String::deserialize(deserializer)?;
    if !encoded.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(serde::de::Error::custom("签名包公钥必须使用十六进制字符"));
    }
    let key = decode::<32>(&encoded).map_err(serde::de::Error::custom)?;
    if key == [0; 32] {
        return Err(serde::de::Error::custom("签名包公钥不能是全零值"));
    }
    Ok(key)
}

impl Document {
    pub(super) fn checked(self) -> io::Result<Policy> {
        let policy = self.signed_packages;
        // 签名是单行 TOML 注释，域分隔符包含末尾 NUL 字节。校验按原字节进行。
        let header = policy.signature_header.strip_prefix("# ").and_then(|text| text.strip_suffix(' '));
        if !header.is_some_and(identifier) || !valid_domain(&policy.signature_domain) {
            return Err(invalid("签名包的签名头或域分隔符无效"));
        }
        if !matches!(policy.first_signed_version, ResourceVersion::SemVer(_)) {
            return Err(invalid("签名包的起始版本必须使用点分版本"));
        }
        if !identifier(&policy.native_release_tag_prefix) {
            return Err(invalid("签名包的原生运行库发行标签前缀无效"));
        }
        Ok(policy)
    }
}

fn valid_domain(value: &str) -> bool {
    // 域属于签名协议原文，仅允许末尾出现一个控制字符。
    value.strip_suffix('\0').is_some_and(|name| (1..=128).contains(&name.len()) && name.bytes().all(|b| b.is_ascii_graphic()))
}

// 值直接拼入签名头或发行标签，禁止空格、路径分隔符及 URL 转义。
fn identifier(value: &str) -> bool {
    (1..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

pub(super) fn configuration() -> io::Result<&'static Policy> {
    // 候选资源和开发镜像即使携带同名表也不参与加载。
    static POLICY: LazyLock<io::Result<Policy>> = LazyLock::new(|| bundled_policy::<Document>()?.checked());
    POLICY.as_ref().map_err(|error| io::Error::new(error.kind(), format!("无法读取随包签名包信任声明：{error}")))
}
