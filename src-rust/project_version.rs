//! 构建和工作树检查共用严格 SemVer，发布源的配置版本不走这里。

use semver::Version;
use serde::{Deserialize, Deserializer, de::DeserializeOwned};
use std::{io, path::Path};

pub(crate) const VERSION_FILE: &str = ".version";

pub(crate) fn decode<T: DeserializeOwned>(path: &Path, bytes: &[u8]) -> io::Result<T> {
    serde_json::from_slice(bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("{} 无效：{e}", path.display())))
}

// 只校验需要的字段；工作树检查无需为更新说明分配空间。
pub(crate) fn deserialize_semver<'de, D: Deserializer<'de>>(decoder: D) -> Result<Version, D::Error> {
    let version = String::deserialize(decoder)?;
    let parsed = version.parse().map_err(|e| serde::de::Error::custom(format!("version {version:?} 不是严格 SemVer：{e}")))?;
    Ok(parsed)
}
