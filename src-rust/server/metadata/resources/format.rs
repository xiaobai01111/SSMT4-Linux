//! 活动清单用 TOML；固定库只存能无损译回 TOML 的 JSON 字段。

use super::{Changes, Disk, Item, PROGRAM_PATH, credentials, invalid};
use crate::server::{resource_updater::manifest::FULL_LIMIT, resource_version::ResourceVersion, source_catalog};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{fs::File, io};

pub(in crate::server) fn toml_value(bytes: &[u8]) -> io::Result<Value> {
    let table: toml::Table = toml::from_slice(bytes).map_err(|_| invalid())?;
    let value = serde_json::to_value(&table)?;
    // JSON cannot represent TOML's NaN/Inf; never silently lose a legal field.
    let roundtrip = toml::Table::deserialize(&value).map_err(|_| invalid())?;
    if roundtrip != table {
        return Err(invalid());
    }
    Ok(value)
}

pub(in crate::server) fn toml_bytes(value: Value, version_first: bool) -> io::Result<Vec<u8>> {
    let mut table: toml::Table = serde_json::from_value(value).map_err(|_| invalid())?;
    let mut result = version_prefix(&mut table, version_first)?;
    result.push_str(&toml::to_string(&table).map_err(|_| invalid())?);
    if result.len() > FULL_LIMIT {
        return Err(invalid());
    }
    Ok(result.into_bytes())
}

// 受账本管理的清单需把版本留在前三行，复用发布时的头部探测规则。
fn version_prefix(table: &mut toml::Table, version_first: bool) -> io::Result<String> {
    if !version_first {
        return Ok(String::new());
    }
    let version = table.remove("version").ok_or_else(invalid)?;
    // 让 TOML 保留原来的整数或带引号的三段式版本，恢复后仍须与账本同型。
    ResourceVersion::try_from(&version).map_err(|_| invalid())?;
    Ok(format!("version = {version}\n"))
}

pub(in crate::server) fn program_value(bytes: &[u8]) -> io::Result<Value> {
    source_catalog::validate_program(bytes).map_err(|_| invalid())?;
    let mut fields = toml_value(bytes)?;
    let mut excluded = Vec::new();
    credentials::redact(&mut fields, PROGRAM_PATH, &mut excluded);
    Ok(json!({"formatVersion":1,"fields":fields,"needsConfiguration":excluded}))
}

// 语法损坏的 TOML 不能提供可安全合并的密钥；它的原字节由同卷批次保全。
fn current_fields(root: Option<&File>, path: &str) -> io::Result<Option<Value>> {
    let Some(root) = root else { return Ok(None) };
    let Some(bytes) = Disk::read_at(root, path)? else { return Ok(None) };
    match toml_value(&bytes) {
        Ok(fields) => Ok(Some(fields)),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn render(path: &str, mut desired: Value, root: Option<&File>) -> io::Result<Vec<u8>> {
    // 宿主只接受公开恢复值，凭据必须从同一份现场清单独立合并。
    if credentials::contains_secret(&desired) {
        return Err(invalid());
    }
    if let Some(current) = current_fields(root, path)? {
        credentials::merge_credentials(&mut desired, current)?;
    }
    toml_bytes(desired, path != PROGRAM_PATH)
}

// 部分字段需由用户另行配置时，禁止把不完整的清单当作有效还原。
pub(super) fn program_files(root: Option<&File>, item: &Item) -> io::Result<Changes> {
    let bytes = render(PROGRAM_PATH, item.value["fields"].clone(), root)?;
    source_catalog::validate_program(&bytes).map_err(|_| credentials::unavailable())?;
    Ok(Changes::from([(PROGRAM_PATH.into(), Some(bytes))]))
}
