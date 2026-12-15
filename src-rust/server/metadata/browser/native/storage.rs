//! 档案目录通过已验证的描述符访问。每个来源和角色独立发布，避免一项损坏遮蔽其他项。
use super::super::{
    identity::Endpoint,
    payload::{MAX_BYTES, Records, bad_record, read_json, validate},
    unavailable, worker,
};
use super::{BOOKMARKS, MODS};
use crate::server::task_cache;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{fs::File, io, os::unix::fs::MetadataExt};

pub(in crate::server::metadata::browser) const DIRECTORY: &str = "SSMT4";

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct Record {
    // 删除后的空值也保留文件，下一次启动不得重新导入已退休的浏览器数据。
    pub document: Option<Value>,
    pub last_id: u64,
}

impl Record {
    // 旧协议保证书签按 ID 严格升序，迁移时从最大存量 ID 继续分配。
    pub(super) fn legacy(document: Option<Value>) -> Self {
        let last_id = document.as_ref().and_then(|v| v["links"].as_array()?.last()?["id"].as_u64()).unwrap_or_default();
        Self { document, last_id }
    }

    // 核验最终发布到同一代目录中的内容。限制读写使用相同的尺寸上限。
    pub(super) fn publish(&self, endpoint: Endpoint<'_>, dir: &File, role: &str) -> io::Result<()> {
        let expected = dir.metadata()?;
        let actual = directory(endpoint)?.ok_or_else(unavailable)?.metadata()?;
        if (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(unavailable());
        }
        if serde_json::to_vec(self)?.len() as u64 > MAX_BYTES {
            return Err(bad_record());
        }
        task_cache::save(dir, name(endpoint, role).as_ref(), self)?;
        let published = read(endpoint, role)?;
        if published.as_ref() != Some(self) {
            return Err(unavailable());
        }
        Ok(())
    }
}

// 文件名仅由来源摘要和已校验的角色产生，避免跨来源串用相同键名。
fn name(endpoint: Endpoint<'_>, role: &str) -> String {
    format!("{}-{role}.json", endpoint.origin.digest)
}

fn directory(endpoint: Endpoint<'_>) -> io::Result<Option<File>> {
    let root = endpoint.profile.open_handoff()?;
    match task_cache::local_child(&root, DIRECTORY.as_ref()) {
        Ok(dir) => Ok(Some(dir)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

// 旧档案可能没有此子目录。只在首次编辑时创建，读操作不改变档案。
pub(super) fn lock(endpoint: Endpoint<'_>) -> io::Result<File> {
    endpoint.profile.check_write_mount()?;
    let dir = task_cache::child(&endpoint.profile.open_handoff()?, DIRECTORY.as_ref())?;
    // 多个窗口共用绑定目录的锁，读到旧表单的写者必须重新比较基线。
    dir.try_lock().map_err(io::Error::from)?;
    Ok(dir)
}

pub(super) fn read(endpoint: Endpoint<'_>, role: &str) -> io::Result<Option<Record>> {
    let Some(dir) = directory(endpoint)? else { return Ok(None) };
    let Some(file) = task_cache::open_record(&dir, name(endpoint, role).as_ref())? else { return Ok(None) };
    // 文件存在但格式错误时返回失败，以免误用已退休的浏览器副本。
    let record: Record = read_json(file)?;
    if let Some(document) = &record.document {
        validate(role, document)?;
    }
    Ok(Some(record))
}

// 在线观测、离线扫描、恢复确认和历史来源复查必须看见相同的权威内容。
pub(in crate::server::metadata::browser) fn overlay(endpoint: Endpoint<'_>, records: &mut Records) -> io::Result<()> {
    if records.unreadable.contains("*") {
        return Ok(());
    }
    for role in [BOOKMARKS, MODS] {
        let result = read(endpoint, role);
        if matches!(result, Ok(None)) {
            continue;
        }
        // 对已切换的角色同时移除旧内容和旧错误，其他角色的读取结果不受影响。
        let _legacy = records.records.remove(role);
        let _was_private = records.credentials.remove(role);
        let _was_unreadable = records.unreadable.remove(role);
        match result {
            Ok(Some(Record { document: Some(value), .. })) => {
                records.records.insert(role.to_owned(), value);
            }
            Err(_) => {
                records.unreadable.insert(role.to_owned());
            }
            _ => (),
        }
    }
    records.validate()
}

// 旧档案的恢复仍由原适配器执行。切换后的角色只允许 Rust 核对和替换。
pub(in crate::server::metadata::browser) fn restore(endpoint: Endpoint<'_>, change: &worker::Change<'_>) -> io::Result<bool> {
    let role = change.role;
    if !matches!(role, BOOKMARKS | MODS) {
        return Ok(false);
    }
    // 先判断数据归属，避免旧档案预检无意创建目录。拿锁后再次读取以排除并发写入。
    let current = read(endpoint, role)?;
    if current.is_none() {
        return Ok(false);
    }
    let dir = lock(endpoint)?;
    let mut record = read(endpoint, role)?.ok_or_else(unavailable)?;
    if record.document.as_ref() != change.before {
        return Err(unavailable());
    }
    if change.verify_only != Some(true) {
        let next = Record::legacy(change.after.cloned());
        record.last_id = record.last_id.max(next.last_id);
        record.document = next.document;
        record.publish(endpoint, &dir, role)?;
    }
    Ok(true)
}
