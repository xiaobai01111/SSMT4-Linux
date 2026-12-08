//! 重放同时核对候选、私有副本和现场；任何第三种状态都停止并保全双方。

use super::{
    super::{GAME, Item, PACKAGE, PROGRAM, PROGRAM_PATH, changes, game, invalid, manifest, tree},
    files::{self, Original},
    journal::{self, Journal, Swap, VERSION},
};
use crate::server::{
    filesystem::FileMark,
    resource_updater::{ledger::Ledger, manifest::FULL_LIMIT},
};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, Read},
};

pub(super) fn changed() -> io::Error {
    io::Error::other("Resource file changed during recovery")
}

pub(super) enum Position {
    Ready,
    Published(Option<File>),
}

// 摘要用于判别前态，原句柄还要留给后态同步，不能在发布后按名字重开。
type Observed = (Original, File);

pub(super) fn position((root, directory): (&File, &File), item: &Item, (index, swap): (usize, &Swap)) -> io::Result<Position> {
    // 即使暂存项已损坏，也先固定和核对现场，且不把读错解释为删除。
    let live = files::live(root, item, &swap.path)?.map(|file| Original::capture(&file).map(|mark| (mark, file))).transpose()?;
    let staged = files::staged(directory, "publish", index)?;
    let removed = files::staged(directory, "removed", index)?;
    match (&swap.after, &swap.publication, removed) {
        (Some(hash), Some(mark), None) => replacement(swap, live, (staged, hash, mark)),
        (None, None, removed) if staged.is_none() => deletion(swap, live, removed),
        _ => Err(changed()),
    }
}

fn replacement(swap: &Swap, live: Option<Observed>, (staged, hash, mark): (Option<File>, &str, &FileMark)) -> io::Result<Position> {
    if let Some(source) = staged {
        // 前态、待改名的 inode 和正文三者都须匹配日志。
        let original = live.as_ref().map(|(original, _)| original);
        if original == swap.before.as_ref() && FileMark::capture(&source)? == *mark && files::file_hash(&source)? == hash {
            return Ok(Position::Ready);
        }
        return Err(changed());
    }
    let Some((original, file)) = live else { return Err(changed()) };
    // 已改名的 inode 必须是原本固定的后态，不凭同一摘要接纳陌生文件。
    if original.hash == hash && mark.after_rename(&FileMark::capture(&file)?) {
        return Ok(Position::Published(Some(file)));
    }
    Err(changed())
}

fn deletion(swap: &Swap, live: Option<Observed>, removed: Option<File>) -> io::Result<Position> {
    if let Some(file) = removed {
        // 归档槽中的原 inode 同时证明发布删除已经发生、字节仍然可找回。
        if live.is_none() && Some(Original::capture(&file)?) == swap.before {
            return Ok(Position::Published(None));
        }
        return Err(changed());
    }
    if live.as_ref().map(|(original, _)| original) == swap.before.as_ref() {
        return Ok(Position::Ready);
    }
    Err(changed())
}

#[derive(PartialEq, Eq)]
pub(super) enum Progress {
    Ready,
    Partial,
    Published,
}

// 归档名最终用于相对改名，只接受应用生成的单层暂存名。
fn header(item: &Item, record: &Journal) -> io::Result<()> {
    if record.version != VERSION || record.candidate != journal::candidate(item)? || !journal::valid_archive(&record.archive) {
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
        let in_candidate = expected.remove(swap.path.as_str());
        if !consistent_swap(swap, in_candidate) {
            return Err(invalid());
        }
    }
    if !expected.is_empty() {
        return Err(invalid());
    }
    Ok(())
}

fn consistent_swap(swap: &Swap, expected: bool) -> bool {
    // 不在候选里的路径只能是删除，且随后还要由原账本证明归属。
    expected == swap.after.is_some()
        && swap.after.is_some() == swap.publication.is_some()
        && (swap.after.is_some() || swap.before.is_some())
}

// 不应存在的副本也要检查，不能默默接纳日志声明之外的文件。
fn check_copy(directory: &File, (prefix, index): (&str, usize), wanted: Option<&String>) -> io::Result<()> {
    let file = files::staged(directory, prefix, index)?;
    let found = file.as_ref().map(files::file_hash).transpose()?;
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
    // 最后一个槽绑定旧账本原件，不用当前已经更新的账本追认删除。
    // 文件内容需再次通过原账本的清单校验，而不是只比对路径名字。
    let ledger = Ledger::from_bytes(&original_bytes(directory, index)?).map_err(|_| invalid())?;
    removed.try_for_each(|entry| owned_deletion(directory, &ledger, entry))
}

fn owned_deletion(directory: &File, ledger: &Ledger, (index, swap): (usize, &Swap)) -> io::Result<()> {
    manifest::child_id(&swap.path)?;
    let raw = original_bytes(directory, index)?;
    if !tree::can_remove(ledger, &swap.path, &raw)? {
        return Err(invalid());
    }
    Ok(())
}

// 在发布任何一步之前核对整组现场；任一第三态都会保全全部原件。
pub(super) fn journal((root, directory): (&File, &File), item: &Item, record: &Journal) -> io::Result<Progress> {
    header(item, record)?;
    paths(item, record)?;
    deletions(directory, item, record)?;
    for (index, file) in record.files.iter().enumerate() {
        copies(directory, index, file)?;
    }
    progress((root, directory), item, record)
}

pub(super) fn progress((root, directory): (&File, &File), item: &Item, record: &Journal) -> io::Result<Progress> {
    // 用同一位置判定器汇总，部分发布并不允许跳过未验证的项。
    let mut published = 0;
    for entry in record.files.iter().enumerate() {
        if matches!(position((root, directory), item, entry)?, Position::Published(_)) {
            published += 1;
        }
    }
    Ok(if published == record.files.len() {
        Progress::Published
    } else if published == 0 {
        Progress::Ready
    } else {
        Progress::Partial
    })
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
