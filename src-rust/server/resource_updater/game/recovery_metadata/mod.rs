//! 只保护已登记游戏包的元数据；媒体和其他交付正文只作本机佐证。

use super::{
    files,
    model::{self, CATALOG, DESCRIPTOR, FILE_LIMIT, Game, Package},
    stage,
};
use crate::server::{
    metadata::{Item, Snapshot, configuration, resources},
    resource_updater::disk::Disk,
};
use serde_json::{Value, json};
use std::{ffi::OsStr, fs::File, io};

mod proof;
mod restore;
mod scan;

pub(in crate::server) use restore::changes;
pub(super) use scan::observe;
pub(in crate::server) use scan::{capture, target};

pub(in crate::server) const CONFIG: &str = "sources.toml";
const CONFIG_LIMIT: usize = 1024 * 1024;

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "Game package metadata is invalid or does not match its local package")
}

// 同一个文件名单同时约束离线发布与崩溃日志重放；不包含安装正文或媒体。
// 发货包有交付描述符时才安排其写入，不能从未登记的正文补造描述符。
pub(in crate::server) fn paths(item: &Item) -> impl Iterator<Item = &'static str> {
    [Some(CONFIG), Some(CATALOG), (!item.value["descriptor"].is_null()).then_some(DESCRIPTOR)].into_iter().flatten()
}

// 即使重放日志提供了相对路径，也只能定位本模块认可的元数据文件。
pub(in crate::server) fn parent<'a>(dir: &File, path: &'a str, create: bool) -> io::Result<(File, &'a OsStr)> {
    if !matches!(path, CONFIG | CATALOG | DESCRIPTOR) {
        return Err(invalid());
    }
    files::parent(dir, path, create).map(|(parent, name)| (parent, OsStr::new(name)))
}

// 安装索引必须为对象；数组或标量不能作为同一业务记录恢复。
fn json_object(raw: &[u8]) -> io::Result<Value> {
    serde_json::from_slice::<serde_json::Map<String, Value>>(raw).map(Value::Object).map_err(|_| invalid())
}

fn bytes(dir: &File, path: &str, limit: usize) -> io::Result<Option<Vec<u8>>> {
    files::optional(files::read_data(dir, path, limit))
}

fn signed(descriptor: &Package, path: &str, bytes: &[u8]) -> bool {
    descriptor.files.iter().any(|entry| entry.path == path && entry.matches(bytes))
}

#[cfg(test)]
mod tests;
