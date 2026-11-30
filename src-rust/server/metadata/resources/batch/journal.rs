//! 日志由同卷暂存目录改名发布。记录只授权候选文件的前态与后态，不接受任意路径。

use super::{
    super::{GAME, Item, PACKAGE, PROGRAM, configuration, invalid, optional},
    files::{self, Original},
    verify,
};
use crate::server::{
    filesystem::{descriptor, write_new_at},
    resource_updater::disk::Disk,
};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{self, Read},
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const RECORD: &str = "journal.json";
pub(super) const PREFIX: &str = ".ssmt4-recovery-";
const LIMIT: u64 = 4 * 1024 * 1024;
// 第 2 版同时绑定原件的 inode 和摘要；旧版日志不能授权删除被替换的同名文件。
pub(super) const VERSION: u32 = 2;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Journal {
    pub version: u32,
    pub candidate: String,
    pub archive: String,
    pub files: Vec<Swap>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Swap {
    pub path: String,
    pub before: Option<Original>,
    // 后态缺失表示删除；存在时只记摘要，实际字节保存在同编号的私有副本。
    pub after: Option<String>,
}

fn slot(item: &Item) -> &str {
    match item.kind.as_str() {
        PROGRAM => ".ssmt4-program-restore",
        GAME => ".ssmt4-package-restore",
        _ => ".ssmt4-manifests-restore",
    }
}

// 日志绑定规范候选；即使路径相同，也不能用另一个恢复点续跑这一批。
pub(super) fn candidate(item: &Item) -> io::Result<String> {
    Ok(crate::checksum::hex(Sha256::digest(serde_json::to_vec(&item.value)?)))
}

// 账本或交付描述符最后发布；进程中断时其余文件仍可按已记录的单步状态继续。
pub(super) fn final_path(item: &Item) -> &str {
    if item.kind == GAME { "manifests/package.json" } else { PACKAGE }
}

// 按发布顺序生成暂存编号，备份、后态和日志共用同一个顺序。
fn build(root: &File, item: &Item, directory: &File) -> io::Result<Vec<Swap>> {
    let mut candidates = super::super::changes(Some(root), item)?;
    let last = final_path(item);
    let final_file = candidates.remove(last).map(|value| (last.to_owned(), value));
    candidates
        .into_iter()
        .chain(final_file)
        .enumerate()
        .map(|(index, (path, bytes))| {
            let before = files::backup((root, item), &path, (directory, index))?;
            let after = bytes.as_deref().map(|raw| files::stage(directory, index, raw)).transpose()?;
            Ok(Swap { path, before, after })
        })
        .collect()
}

// 暂存与活动目录同卷；前后态完整核验后才发布可重放的日志。
pub(super) fn snapshot(root: &File, item: &Item) -> io::Result<(File, Journal)> {
    let staging = tempfile::Builder::new().prefix(PREFIX).permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(root))?;
    let archive = staging.path().file_name().and_then(OsStr::to_str).ok_or_else(invalid)?.to_owned();
    let directory = File::open(staging.path())?;
    let journal = Journal { files: build(root, item, &directory)?, version: VERSION, candidate: candidate(item)?, archive };
    verify::journal((root, &directory), item, &journal)?;
    write_new_at(&directory, OsStr::new(RECORD), |out| Ok(serde_json::to_writer(out, &journal)?))?;
    // 不覆盖旧日志；一旦活动名称可见，就不能让临时目录自动清理接管。
    renameat_with(root, journal.archive.as_str(), root, slot(item), RenameFlags::NOREPLACE)?;
    drop(staging.keep());
    root.sync_all()?;
    Ok((directory, journal))
}

// 只解析自己用户的私有日志，并限制读取量，避免损坏的记录占满内存。
fn read_record(directory: &File) -> io::Result<Journal> {
    let meta = directory.metadata()?;
    if meta.mode() & 0o077 != 0 || meta.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid());
    }
    let record = configuration::raw_file(directory, OsStr::new(RECORD))?.ok_or_else(invalid)?;
    let mut raw = Vec::new();
    let size = record.take(LIMIT + 1).read_to_end(&mut raw)?;
    if size as u64 > LIMIT {
        return Err(invalid());
    }
    serde_json::from_slice(&raw).map_err(|_| invalid())
}

// 从未由本批次授权的路径不能被重放；已发布文件也必须让其余暂存原件继续可读。
pub(super) fn load_active(root: &File, item: &Item) -> io::Result<Option<(File, Journal)>> {
    let Some(directory) = optional(Disk::open_directory(root, slot(item)))? else {
        return Ok(None);
    };
    let journal = read_record(&directory)?;
    verify::journal((root, &directory), item, &journal)?;
    verify::replay(root, item, &journal)?;
    Ok(Some((directory, journal)))
}

// 批次完成不删除原件。归档改名失败时，仍以活动日志保留整个保全目录。
pub(super) fn finish(root: &File, item: &Item, journal: &Journal) -> io::Result<()> {
    renameat_with(root, slot(item), root, journal.archive.as_str(), RenameFlags::NOREPLACE)?;
    root.sync_all()
}
