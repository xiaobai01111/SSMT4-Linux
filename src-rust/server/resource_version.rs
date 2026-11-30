//! 发布版本保留历史整数；点分版本始终属于更新的发布世代。
//! 清单、账本和日志用同一种类型核对版本，格式迁移不等同于数字升版。

use serde::{Deserialize, Deserializer, Serialize, Serializer, de};
use std::{fmt, num::TryFromIntError, str::FromStr};

#[derive(Debug, thiserror::Error)]
pub(crate) enum ResourceVersionError {
    #[error("资源版本必须为非负的 64 位整数或规范的 major.minor.patch 字符串")]
    Type,
    #[error("点分资源版本不允许正负号、预发布标记或构建元数据")]
    Suffix,
    #[error("点分资源版本不符合 major.minor.patch：{0}")]
    SemVer(#[from] semver::Error),
    #[error("历史资源版本必须为非负的 64 位有符号整数：{0}")]
    Legacy(#[from] TryFromIntError),
}

// 派生顺序先比较声明次序，再比较分量；任何历史整数都早于任意点分版本。
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ResourceVersion {
    Legacy(u64),
    // 只保存核心版本分量，预发布和构建信息不参与资源发布。
    SemVer([u64; 3]),
}

impl ResourceVersion {
    // TOML 的整数上限也适用于日志和预览中的 JSON，确保历史值可写回账本。
    fn legacy(n: i64) -> Result<Self, ResourceVersionError> {
        Ok(Self::Legacy(n.try_into()?))
    }
}

impl FromStr for ResourceVersion {
    type Err = ResourceVersionError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // 在调用 SemVer 解析器前拒绝后缀，避免为不会接受的元数据分配内存。
        if text.contains(['-', '+']) {
            return Err(ResourceVersionError::Suffix);
        }
        let v = semver::Version::parse(text)?;
        Ok(Self::SemVer([v.major, v.minor, v.patch]))
    }
}

impl fmt::Display for ResourceVersion {
    // 文本用于日志和进度；是否带引号由序列化格式决定。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Legacy(n) => write!(f, "{n}"),
            Self::SemVer([major, minor, patch]) => write!(f, "{major}.{minor}.{patch}"),
        }
    }
}

impl TryFrom<&toml::Value> for ResourceVersion {
    type Error = ResourceVersionError;

    // 头部探测已解析到 TOML 值，直接校验版本，不再编码一份临时清单。
    fn try_from(value: &toml::Value) -> Result<Self, Self::Error> {
        match value {
            toml::Value::Integer(n) => Self::legacy(*n),
            toml::Value::String(text) => text.parse(),
            _ => Err(ResourceVersionError::Type),
        }
    }
}

impl Serialize for ResourceVersion {
    // 历史值必须仍是数字，不能写成字符串，否则旧日志的输入格式会改变。
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            // 即使调用方直接构造历史值，序列化也不能突破原来的有符号范围。
            Self::Legacy(n) => {
                let n = i64::try_from(*n).map_err(serde::ser::Error::custom)?;
                serializer.serialize_i64(n)
            }
            Self::SemVer(_) => serializer.collect_str(self),
        }
    }
}

impl<'de> Deserialize<'de> for ResourceVersion {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // 直接接受输入的目标类型，不用先构造动态值，也不把坏字符串当作缺省版本。
        struct VersionVisitor;

        impl de::Visitor<'_> for VersionVisitor {
            type Value = ResourceVersion;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("非负的 64 位整数或规范的 major.minor.patch 字符串")
            }

            fn visit_i64<E: de::Error>(self, n: i64) -> Result<Self::Value, E> {
                ResourceVersion::legacy(n).map_err(E::custom)
            }

            fn visit_u64<E: de::Error>(self, n: u64) -> Result<Self::Value, E> {
                // JSON 会将正数传给无符号访问器，仍按历史的 i64 上限判断。
                let n = i64::try_from(n).map_err(|e| E::custom(ResourceVersionError::Legacy(e)))?;
                self.visit_i64(n)
            }

            fn visit_str<E: de::Error>(self, s: &str) -> Result<Self::Value, E> {
                let version = s.parse().map_err(E::custom)?;
                Ok(version)
            }
        }

        deserializer.deserialize_any(VersionVisitor)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn orders_by_era_and_numeric_components() -> serde_json::Result<()> {
        // 最大历史整数也低于零点分版，同时验证 10 在同一分量上大于 9。
        let versions = ["9223372036854775807", r#""0.0.0""#, r#""1.0.0""#, r#""1.9.0""#, r#""1.10.0""#, r#""2.0.0""#];
        let mut previous = None;
        for raw in versions {
            let version = serde_json::from_str::<ResourceVersion>(raw)?;
            assert!(previous.is_none_or(|old| old < version));
            previous = Some(version);
        }
        Ok(())
    }

    #[test]
    fn preserves_wire_types_and_rejects_noncanonical_values() -> Result<(), Box<dyn std::error::Error>> {
        #[derive(Debug, Deserialize, Serialize)]
        struct Versions {
            legacy: ResourceVersion,
            release: ResourceVersion,
        }
        // 混合账本需要同时保留数字历史值和字符串新版本。
        let json = r#"{"legacy":3,"release":"1.0.0"}"#;
        let toml = "legacy = 3\nrelease = \"1.0.0\"\n";
        let from_json: Versions = serde_json::from_str(json)?;
        let from_toml: Versions = toml::from_str(toml)?;
        assert_eq!(toml::to_string(&from_json)?, toml);
        assert_eq!(serde_json::to_string(&from_toml)?, json);
        // 禁止引号整数、非规范分量和越界值绕过比较顺序。
        for invalid in [
            r#""3""#,
            r#""01.0.0""#,
            r#""+1.0.0""#,
            r#""1.0""#,
            r#""1.0.0.0""#,
            r#""1.0.0-rc.1""#,
            r#""1.0.0+build""#,
            r#""1.0.18446744073709551616""#,
            "-1",
            "2.0",
            "9223372036854775808",
        ] {
            assert!(serde_json::from_str::<ResourceVersion>(invalid).is_err(), "{invalid}");
        }
        Ok(())
    }
}
