//! 重放同时核对候选、私有副本和现场；任何第三种状态都停止并保全双方。

use super::{
    super::{GAME, Item, PACKAGE, PROGRAM, PROGRAM_PATH, changes, game, invalid, manifest, tree},
    files::{self, Original},
    journal::{self, Journal, PREFIX, Swap, VERSION},
};
use crate::server::resource_updater::{ledger::Ledger, manifest::FULL_LIMIT};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
};

pub(super) fn changed() -> io::Error {
    io::Error::other("Resource file changed during recovery")
}

// 原件用身份和字节双重核对；后态按内容确认，因此已发布的新 inode 可以重放。
pub(super) fn reached(swap: &Swap, actual: Option<&Original>) -> bool {
    actual.map(|file| &file.hash) == swap.after.as_ref()
}

// 归档名最终用于相对改名，只接受应用生成的单层暂存名。
fn header(item: &Item, record: &Journal) -> io::Result<()> {
    let leaf = record.archive.strip_prefix(PREFIX).ok_or_else(invalid)?;
    if record.version != VERSION
        || record.candidate != journal::candidate(item)?
        || leaf.is_empty()
        || !leaf.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(invalid());
    }
    Ok(())
}

// 需要写入的路径只由候选确定；额外的删除路径须另行证明归属。
fn expected(item: &Item) -> io::Result<BTreeSet<&str>> {
    match item.kind.as_str() {
        PROGRAM => Ok(BTreeSet::from([PROGRAM_PATH])),
        GAME => Ok(game::paths(item).collect()),
        _ => {
            let fields = item.value["manifests"].as_object().ok_or_else(invalid)?;
            Ok(fields.keys().map(String::as_str).chain([PACKAGE]).collect())
        }
    }
}

// 账本或交付描述符最后发布；拒绝重复路径，避免对同一路径做两步操作。
fn paths(item: &Item, record: &Journal) -> io::Result<()> {
    let mut expected = expected(item)?;
    let last = journal::final_path(item);
    if expected.contains(last) && record.files.last().is_none_or(|file| file.path != last) {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    for swap in &record.files {
        if !seen.insert(swap.path.as_str()) {
            return Err(invalid());
        }
        // 不在候选里的路径只能是删除，且随后还要由原账本证明归属。
        if expected.remove(swap.path.as_str()) != swap.after.is_some() {
            return Err(invalid());
        }
    }
    if !expected.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

// 不应存在的副本也要检查，不能默默接纳日志声明之外的文件。
fn check_copy(directory: &File, (prefix, index): (&str, usize), wanted: Option<&String>) -> io::Result<()> {
    let mut file = files::staged(directory, prefix, index)?;
    let found = file.as_mut().map(files::file_hash).transpose()?;
    if found.as_ref() != wanted {
        return Err(invalid());
    }
    Ok(())
}

fn copies(directory: &File, index: usize, file: &Swap) -> io::Result<()> {
    check_copy(directory, ("before", index), file.before.as_ref().map(|f| &f.hash))?;
    check_copy(directory, ("after", index), file.after.as_ref())
}

// 此处只解析原账本与待删清单；仍按清单读取上限限制私有副本。
fn original_bytes(directory: &File, index: usize) -> io::Result<Vec<u8>> {
    let file = files::staged(directory, "before", index)?.ok_or_else(invalid)?;
    let mut raw = Vec::new();
    let size = file.take(FULL_LIMIT as u64 + 1).read_to_end(&mut raw)?;
    if size > FULL_LIMIT {
        return Err(invalid());
    }
    Ok(raw)
}

// 已发布的删除在活动树中不可见，仍须由保存的原账本与原清单证明其权限。
fn deletions(directory: &File, item: &Item, record: &Journal) -> io::Result<()> {
    let removed = record.files.iter().enumerate().filter(|(_, file)| file.after.is_none());
    let mut removed = removed.peekable();
    if removed.peek().is_none() {
        return Ok(());
    }
    if matches!(item.kind.as_str(), PROGRAM | GAME) {
        return Err(invalid());
    }
    let index = record.files.len().checked_sub(1).ok_or_else(invalid)?;
    let ledger = Ledger::from_bytes(&original_bytes(directory, index)?).map_err(|_| invalid())?;
    removed.try_for_each(|(index, file)| {
        manifest::child_id(&file.path)?;
        let raw = original_bytes(directory, index)?;
        if !tree::can_remove(&ledger, &file.path, &raw)? {
            return Err(invalid());
        }
        Ok(())
    })
}

// 在发布任何一步之前核对整组现场；任一第三态都会保全全部原件。
pub(super) fn journal((root, directory): (&File, &File), item: &Item, record: &Journal) -> io::Result<()> {
    header(item, record)?;
    paths(item, record)?;
    deletions(directory, item, record)?;
    for (index, file) in record.files.iter().enumerate() {
        copies(directory, index, file)?;
        let actual = files::read_original(root, item, &file.path)?;
        // 后态可能是中断前已完成的一步，不要求它复用原文件的 inode。
        if actual != file.before && !reached(file, actual.as_ref()) {
            return Err(changed());
        }
    }
    Ok(())
}

fn expected_digest(swap: &Swap, raw: Option<Vec<u8>>) -> io::Result<()> {
    // 不存在的候选与已删除的暂存项同为 None，不需要计算摘要。
    let found = raw.map(|bytes| crate::checksum::hex(Sha256::digest(bytes)));
    if found != swap.after {
        return Err(invalid());
    }
    Ok(())
}

// 对照当前可验证的发布值，避免把同摘要候选的日志换成其他暂存内容。
pub(super) fn replay(root: &File, item: &Item, record: &Journal) -> io::Result<()> {
    let mut desired = changes(Some(root), item)?;
    // 已完成的删除可能从当前计划消失；完整白名单和原账本已在前一步核对。
    for file in &record.files {
        let raw = desired.remove(&file.path).flatten();
        expected_digest(file, raw)?;
    }
    if !desired.is_empty() {
        return Err(invalid());
    }
    Ok(())
}
