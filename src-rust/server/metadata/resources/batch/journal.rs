//! 日志由同卷暂存目录改名发布。记录只授权候选文件的前态与后态，不接受任意路径。

use super::{
    super::{GAME, Item, PACKAGE, PROGRAM, configuration, invalid, optional},
    files::{self, Original},
    verify::{self, Progress},
};
use crate::server::{
    filesystem::{FileIdentity, FileMark, descriptor, write_new_at},
    resource_updater::disk::Disk,
};
use rustix::fs::{RenameFlags, renameat_with};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs::{File, Permissions},
    io::{self, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
};

const RECORD: &str = "journal.json";
pub(super) const PREFIX: &str = ".ssmt4-recovery-";
const LIMIT: u64 = 4 * 1024 * 1024;
// 第 3 版的公开后态必须来自预先固定的独立文件。无此证明的旧日志只保留。
pub(super) const VERSION: u32 = 3;

// 记录摘要与目录身份共同绑定，不能把一个批次的票据用于另一组同名文件。
#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(in crate::server::metadata) struct Ticket {
    archive: String,
    directory: FileIdentity,
    record: String,
}

#[derive(PartialEq, Eq)]
pub(super) enum Phase {
    Prepared,
    Active,
    Archived,
}

// 磁盘格式独立于执行阶段：归档后仍用同一日志证明公开后态。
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
    // 后态缺失表示删除；存在时同时绑定事先生成的公开 inode 和候选字节。
    pub after: Option<String>,
    pub publication: Option<FileMark>,
}

// 各恢复根使用当前类别唯一的活动槽，阻止同类别批次交错发布。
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
            let staged = bytes.as_deref().map(|raw| files::stage(directory, index, raw)).transpose()?;
            let (after, publication) = staged.unzip();
            Ok(Swap { path, before, after, publication })
        })
        .collect()
}

// 保全目录和文件先持久化；SQLite 记录 ticket 后才可启用这个批次。
pub(super) fn snapshot(root: &File, item: &Item) -> io::Result<Ticket> {
    require_idle(root, item)?;
    let staging = tempfile::Builder::new().prefix(PREFIX).permissions(Permissions::from_mode(0o700)).tempdir_in(descriptor(root))?;
    let archive = staging.path().file_name().and_then(OsStr::to_str).ok_or_else(invalid)?.to_owned();
    let directory = Disk::open_directory(root, &archive)?;
    let journal = Journal { files: build(root, item, &directory)?, version: VERSION, candidate: candidate(item)?, archive };
    if verify::journal((root, &directory), item, &journal)? != Progress::Ready {
        return Err(verify::changed());
    }
    let raw = serde_json::to_vec(&journal)?;
    // 同样的上限在回读处实施；不生成以后不能续跑的票据。
    if raw.len() as u64 > LIMIT {
        return Err(invalid());
    }
    write_new_at(&directory, OsStr::new(RECORD), |out| out.write_all(&raw))?;
    let ticket = Ticket { archive: journal.archive, directory: FileMark::capture(&directory)?.identity, record: record_digest(&raw) };
    root.sync_all()?;
    drop(staging.keep());
    Ok(ticket)
}

fn record_digest(raw: &[u8]) -> String {
    crate::checksum::hex(Sha256::digest(raw))
}

pub(super) fn valid_archive(name: &str) -> bool {
    name.strip_prefix(PREFIX).is_some_and(|leaf| !leaf.is_empty() && leaf.bytes().all(|b| b.is_ascii_alphanumeric()))
}

// 只解析自己用户的私有日志，并限制读取量，避免损坏的记录占满内存。
fn read_record(directory: &File, ticket: &Ticket) -> io::Result<Journal> {
    let meta = directory.metadata()?;
    if meta.mode() & 0o077 != 0
        || meta.uid() != rustix::process::geteuid().as_raw()
        || FileMark::capture(directory)?.identity != ticket.directory
    {
        return Err(invalid());
    }
    let record = configuration::raw_file(directory, OsStr::new(RECORD))?.ok_or_else(invalid)?;
    let mut raw = Vec::new();
    let size = record.take(LIMIT + 1).read_to_end(&mut raw)?;
    if size as u64 > LIMIT || record_digest(&raw) != ticket.record {
        return Err(invalid());
    }
    serde_json::from_slice(&raw).map_err(|_| invalid())
}

// 只把路径不存在视为空闲；其他目录或挂载读错仍阻止发布。
pub(in crate::server::metadata::resources) fn require_idle(root: &File, item: &Item) -> io::Result<()> {
    if optional(Disk::open_directory(root, slot(item)))?.is_some() {
        return Err(verify::changed());
    }
    Ok(())
}

pub(super) fn load(root: &File, item: &Item, ticket: &Ticket) -> io::Result<(File, Journal, Phase)> {
    if !valid_archive(&ticket.archive) {
        return Err(invalid());
    }
    let active = optional(Disk::open_directory(root, slot(item)))?;
    let in_slot = active.is_some();
    let directory = match active {
        Some(active) => active,
        None => Disk::open_directory(root, &ticket.archive)?,
    };
    let journal = read_record(&directory, ticket)?;
    if journal.archive != ticket.archive {
        return Err(invalid());
    }
    let progress = verify::journal((root, &directory), item, &journal)?;
    let phase = phase(in_slot, progress)?;
    // 已归档只验证发行过的后态；不以新的活树重新生成候选。
    if phase != Phase::Archived {
        verify::replay(root, item, &journal)?;
    }
    Ok((directory, journal, phase))
}

fn phase(in_slot: bool, progress: Progress) -> io::Result<Phase> {
    match (in_slot, progress) {
        (true, _) => Ok(Phase::Active),
        (false, Progress::Ready) => Ok(Phase::Prepared),
        (false, Progress::Published) => Ok(Phase::Archived),
        // 部分发布必须仍占有活动槽，否则不能判定其后续写入权。
        (false, Progress::Partial) => Err(verify::changed()),
    }
}

// 先占有类别专属活动槽，再允许移动任何公开文件。
pub(super) fn activate(root: &File, item: &Item, journal: &Journal) -> io::Result<()> {
    renameat_with(root, journal.archive.as_str(), root, slot(item), RenameFlags::NOREPLACE)?;
    root.sync_all()
}

// 批次完成不删除原件。归档改名失败时，仍以活动日志保留整个保全目录。
pub(super) fn finish(root: &File, item: &Item, journal: &Journal) -> io::Result<()> {
    renameat_with(root, slot(item), root, journal.archive.as_str(), RenameFlags::NOREPLACE)?;
    root.sync_all()
}
