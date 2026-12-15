//! 总索引登记相对路径。头部探测只识别前三行中的顶层 TOML 版本。

use super::invalid;
use crate::server::{migoto, proton, resource_version::ResourceVersion};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

pub(in crate::server) const INDEX: &str = "resource/sources.toml";
// 账本只在这一个本地位置使用，Git 来源无法将它解析成子清单路径。
pub(in crate::server) const PACKAGE: &str = "resource/package.toml";
pub(super) const HEADER_LIMIT: usize = 4096;
pub(in crate::server) const FULL_LIMIT: usize = 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server) struct Index {
    pub version: ResourceVersion,
    // 顺序由发布者给定，局部失败时该顺序决定哪些资源已经独立提交。
    pub files: Option<Vec<String>>,
    // 发行者也可在总索引内登记更新源。旧索引省略时从分发总索引补入，空数组显式停用更新。
    pub sources: Option<Vec<toml::Table>>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum Kind {
    #[default]
    ComponentReleases,
    SignedPackages,
    ModSources,
}

#[derive(Deserialize)]
struct Registry {
    manifest_types: BTreeMap<String, Kind>,
}

impl Registry {
    fn load() -> io::Result<Self> {
        let registry: Self = crate::server::filesystem::runtime::release::bundled_policy()?;
        registry.check()?;
        Ok(registry)
    }

    fn check(&self) -> io::Result<()> {
        // 比较前按 ASCII 大小写统一，避免同一文件落入两个不同的校验协议。
        let mut paths = HashSet::new();
        for path in self.manifest_types.keys() {
            child_id(path)?;
            if !paths.insert(path.to_ascii_lowercase()) {
                return Err(invalid(format!("随包清单协议重复登记 {path}")));
            }
        }
        self.signed_packages()?;
        Ok(())
    }

    // 加载器读取的清单与更新器要求验签的清单共用这一条路径登记。
    fn signed_packages(&self) -> io::Result<&str> {
        let mut paths = self.manifest_types.iter().filter(|(_, kind)| **kind == Kind::SignedPackages);
        let (path, _) = paths.next().ok_or_else(|| invalid("随包声明缺少签名包清单"))?;
        if paths.next().is_some() {
            return Err(invalid("随包声明重复登记签名包清单"));
        }
        Ok(path)
    }
}

pub(in crate::server) fn child_id(path: &str) -> io::Result<&str> {
    let id = path.strip_suffix("/sources.toml").unwrap_or("");
    let usable = id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'));
    // 保留控制目录、受信任的运行策略和程序更新源，路径不能指向账本或 Git 自己的文件。
    if !usable || id.len() > 64 || ["resource", "SSMT4-Linux", "Runtime"].iter().any(|s| id.eq_ignore_ascii_case(s)) {
        return Err(invalid(format!("非法的子清单路径 {path:?}")));
    }
    Ok(id)
}

/// 目录树可能还包含程序源、账本及其他文件；只接受一级资源目录的正式清单。
pub(super) fn discovered<'a>(paths: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut files: Vec<_> = paths.filter(|path| child_id(path).is_ok()).map(str::to_owned).collect();
    files.sort();
    files.dedup();
    files
}

fn header_text(bytes: &[u8]) -> io::Result<&str> {
    // 换行符也计入预算；短文件可在第三行之前正常结束。
    let end = bytes.iter().take(HEADER_LIMIT).enumerate().filter(|(_, b)| **b == b'\n').nth(2).map_or(bytes.len(), |(i, _)| i + 1);
    if end > HEADER_LIMIT {
        return Err(invalid("清单前三行超过 4096 字节"));
    }
    std::str::from_utf8(&bytes[..end]).map_err(invalid)
}

pub(super) fn header_version(bytes: &[u8]) -> io::Result<ResourceVersion> {
    let header = header_text(bytes)?;
    // 后续二进制或非法字节只有在需要完整清单时才参与验证。
    let mut offset = 0;
    let mut version = None;
    for line in header.split_inclusive('\n') {
        let before = &header[..offset];
        offset += line.len();
        // 只解析到版本赋值的行尾。第三行可能刚好开始一个跨行的列表。
        // 前缀仍在多行字符串或数组中时，该行不能重新定义顶层键。
        if is_version_key(line) && (version.is_none() || toml::from_str::<toml::Table>(before).is_ok()) {
            let table: toml::Table = toml::from_str(&header[..offset]).map_err(invalid)?;
            let field = table.get("version");
            version =
                field.map(ResourceVersion::try_from).transpose().map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        }
    }
    version.ok_or_else(|| invalid("清单前三行缺少顶层 version"))
}

fn is_version_key(line: &str) -> bool {
    let Some((key, _)) = line.split_once('=') else {
        return false;
    };
    let key = key.trim_start_matches('\u{feff}').trim();
    if key == "version" {
        return true;
    }
    // 由 TOML 解析器处理引号和 Unicode 转义，等价拼写也能发现重复键。
    key.starts_with(['\'', '"']) && toml::from_str::<toml::Table>(&format!("{key}=0")).is_ok_and(|table| table.contains_key("version"))
}

impl Index {
    pub fn from_bytes(bytes: &[u8]) -> io::Result<Self> {
        // 全文解析还会拒绝重复键、缺失列表和截断的多行字段。
        check_size(bytes)?;
        let index: Self = toml::from_slice(bytes).map_err(invalid)?;
        if index.version != header_version(bytes)? {
            return Err(invalid("总索引的文件头与正文版本不同"));
        }
        let mut seen = HashSet::new();
        // 重复登记会使同一文件在一次更新中拥有两个发布位置。
        for path in index.files.iter().flatten() {
            if !seen.insert(child_id(path)?.to_ascii_lowercase()) {
                return Err(invalid(format!("总索引重复登记 {path}")));
            }
        }
        Ok(index)
    }
}

pub(super) fn check_size(bytes: &[u8]) -> io::Result<()> {
    if bytes.len() > FULL_LIMIT {
        return Err(invalid("资源文件超过 1 MiB"));
    }
    Ok(())
}

fn registry() -> io::Result<&'static Registry> {
    static TYPES: std::sync::LazyLock<io::Result<Registry>> = std::sync::LazyLock::new(Registry::load);
    TYPES.as_ref().map_err(|error| io::Error::new(error.kind(), format!("无法读取随包清单协议：{error}")))
}

pub(in crate::server) fn signed_package_path() -> io::Result<&'static str> {
    registry()?.signed_packages()
}

// 校验协议只取自随包登记。旧总索引和用户编辑的来源不能改变签名要求。
fn protocol(path: &str) -> io::Result<Kind> {
    let registry = registry()?;
    let kind = registry.manifest_types.iter().find(|(key, _)| key.eq_ignore_ascii_case(path)).map(|(_, kind)| *kind).unwrap_or_default();
    Ok(kind)
}

fn validate(path: &str, bytes: &[u8], publication: bool) -> io::Result<ResourceVersion> {
    check_size(bytes)?;
    if path == INDEX {
        return Ok(Index::from_bytes(bytes)?.version);
    }
    child_id(path)?;
    let version = match protocol(path)? {
        Kind::ModSources => migoto::mod_sources::version(bytes)?,
        Kind::SignedPackages => proton::Manifest::Packages { direct: migoto::validate_sources(bytes)? }.version(bytes, publication)?,
        Kind::ComponentReleases => proton::Manifest::Component.version(bytes, publication)?,
    };
    if version != header_version(bytes)? {
        return Err(invalid("子清单的文件头与正文版本不同"));
    }
    Ok(version)
}

pub(super) fn validate_remote(path: &str, bytes: &[u8]) -> io::Result<ResourceVersion> {
    validate(path, bytes, true)
}

pub(in crate::server) fn validate_local(path: &str, bytes: &[u8]) -> io::Result<ResourceVersion> {
    // 历史活动配置支持按来源单独报错，整体结构和版本仍需严格有效。
    validate(path, bytes, false)
}

#[cfg(test)]
#[test]
fn signed_protocol_requires_one_unambiguous_manifest_path() {
    let registry = |entries: &str| toml::from_str::<Registry>(&format!("[manifest_types]\n{entries}")).unwrap();
    let signed = "\"Signer/sources.toml\" = \"signed-packages\"\n";
    // 新组件不需要补录类型。签名包路径必须唯一，并遵守普通清单的路径边界。
    let valid = registry(signed);
    valid.check().unwrap();
    assert_eq!(valid.signed_packages().unwrap(), "Signer/sources.toml");
    assert_eq!(protocol("NewComponent/sources.toml").unwrap(), Kind::ComponentReleases);
    assert!(registry("").check().is_err());
    assert!(registry(&format!("{signed}\"Second/sources.toml\" = \"signed-packages\"")).check().is_err());
    assert!(registry(&format!("{signed}\"signer/sources.toml\" = \"component-releases\"")).check().is_err());
    assert!(registry("\"../Signer/sources.toml\" = \"signed-packages\"").check().is_err());
}
