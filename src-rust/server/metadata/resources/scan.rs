//! 扫描不能接管正常写者留下的发布凭据，也不会把待发布的资源树误判为已损坏。

use super::{Disk, GAME, Item, PACKAGE, PROGRAM, PROGRAM_PATH, TREE, configuration, game, optional, program_value, tree_value};
use crate::server::{
    filesystem::open_existing,
    metadata::Snapshot,
    resource_updater::{
        ledger::Ledger,
        manifest::{INDEX, Index},
        manifest_publication, metadata_pending,
    },
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{collections::BTreeSet, fs::File, io, path::Path};

// 根锁覆盖全部资源键；程序目录锁只覆盖对应来源，不能挡住正常游戏比较。
pub(in crate::server::metadata) const BUSY_REASON: &str = "dataRecovery.reason.resourceBusy";
pub(in crate::server::metadata) const ROOT_SCOPE: (&str, &str) = ("resource", "*");
const PROGRAM_SCOPE: (&str, &str) = (PROGRAM, "program");

fn lock_available(directory: &File) -> io::Result<bool> {
    match configuration::try_read_lock(directory) {
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(false),
        result => result.map(|()| true),
    }
}

// 比较器和凭据核销共享同一标记；没有锁保护的读数不能作为删除证据。
fn capture_lock(directory: &File, snapshot: &mut Snapshot, (kind, key): (&str, &str)) -> io::Result<bool> {
    let available = lock_available(directory)?;
    if !available {
        snapshot.deferred.insert((kind.into(), key.into()));
        snapshot.issues.push((kind.into(), key.into(), BUSY_REASON.into()));
    }
    Ok(available)
}

// 检查路径时用同一目录句柄持锁，不会介入首次创建或替换根目录。
fn open_root(data: &Path) -> io::Result<Option<(File, File)>> {
    let Some(data) = optional(open_existing(data))? else { return Ok(None) };
    Ok(optional(Disk::open_directory(&data, "resource"))?.map(|root| (data, root)))
}

fn program_directory(root: &File) -> io::Result<Option<File>> {
    Ok(optional(Disk::parent_at(root, PROGRAM_PATH, false))?.map(|(directory, _)| directory))
}

// 缓存报告只在原来等待的域可复查时重读；目录变化或其他读错交给完整扫描。
pub(in crate::server::metadata) fn lock_still_busy(data: &Path, program_only: bool) -> bool {
    let probe = || -> io::Result<bool> {
        let Some((_, root)) = open_root(data)? else { return Ok(false) };
        if !lock_available(&root)? {
            return Ok(!program_only);
        }
        if !program_only {
            return Ok(false);
        }
        let Some(directory) = program_directory(&root)? else { return Ok(false) };
        Ok(!lock_available(&directory)?)
    };
    probe().unwrap_or(false)
}

// 单个见证通过资源根句柄打开父目录，不按用户可替换的绝对路径取原件。
fn witness(root: &File, path: &str) -> io::Result<Option<String>> {
    let Some((parent, name)) = optional(Disk::parent_at(root, path, false))? else { return Ok(None) };
    configuration::file_witness(&parent, name)
}

// 总索引和账本互为补充：任一损坏时，另一个仍可能指出缺失的登记文件。
fn witness_paths(root: &File) -> io::Result<BTreeSet<String>> {
    let mut paths = BTreeSet::from([INDEX.to_owned(), PACKAGE.to_owned()]);
    paths.extend(Disk::manifests_at(root)?);
    let ledger = Disk::read_at(root, PACKAGE)?;
    if let Some(Ok(ledger)) = ledger.as_deref().map(Ledger::from_bytes) {
        paths.extend(ledger.entries().map(|(path, _)| path));
    }
    let index = Disk::read_at(root, INDEX)?;
    if let Some(Ok(index)) = index.as_deref().map(Index::from_bytes) {
        paths.extend(index.files.into_iter().flatten());
    }
    Ok(paths)
}

// 即使控制文件无法解析，也把其原字节和已发现子项纳入现场见证。
// 摘要同时编码相对路径和是否存在，不能用其他路径下的相同字节通过复查。
fn tree_witness(root: &File) -> io::Result<String> {
    let mut hash = Sha256::new();
    for path in witness_paths(root)? {
        hash.update(path.len().to_le_bytes());
        hash.update(&path);
        if let Some(file) = witness(root, &path)? {
            hash.update(file);
        }
        hash.update([0]);
    }
    Ok(crate::checksum::hex(hash.finalize()))
}

fn record_value(snapshot: &mut Snapshot, (kind, key): (&str, &str), value: Option<Value>) {
    if let Some(value) = value {
        snapshot.items.push(Item { kind: kind.into(), key: key.into(), value });
    }
}

fn observe_tree((data, root): (&File, &File), snapshot: &mut Snapshot) -> io::Result<()> {
    let error = match tree_value(root, None) {
        Ok(value) => {
            record_value(snapshot, (TREE, "tree"), value);
            return Ok(());
        }
        Err(error) => error,
    };
    // 其他种类的发布也可能影响资源见证；不能为这次扫描提供恢复方向。
    if !metadata_pending(data)?
        && let Ok(value) = tree_witness(root)
    {
        snapshot.witnesses.insert((TREE.into(), "tree".into()), value);
    }
    // 只公开固定文件角色，不转发可能含绝对路径、TOML 内容或凭据的原错误。
    let message = format!("无法校验资源总索引 resource/sources.toml、已登记资源清单或资源账本 resource/package.toml（{}）", error.kind());
    snapshot.issues.push((TREE.into(), "tree".into(), message));
    Ok(())
}

// 有效的旧发布应由正常启动重放；无法验证的发布不能被异常处理覆盖。
fn capture_tree((data, root): (&File, &File), config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    match manifest_publication(data, root, config) {
        Ok(true) => {
            snapshot.deferred.insert((TREE.into(), "tree".into()));
            snapshot.issues.push((TREE.into(), "tree".into(), "Verified resource publication is waiting for normal startup".into()));
        }
        Err(error) => {
            snapshot.issues.push((TREE.into(), "tree".into(), format!("Cannot validate pending resource publication ({})", error.kind())));
        }
        Ok(false) => return observe_tree((data, root), snapshot),
    }
    Ok(())
}

// 程序来源另有正常写者，资源根的共享锁不能替代对应父目录的共享锁。
fn capture_program(root: &File, snapshot: &mut Snapshot) -> io::Result<()> {
    let Some(directory) = program_directory(root)? else { return Ok(()) };
    let read = match capture_lock(&directory, snapshot, PROGRAM_SCOPE) {
        Ok(false) => return Ok(()),
        result => result.and_then(|_| Disk::read_at(root, PROGRAM_PATH)),
    };
    match read.and_then(|bytes| bytes.as_deref().map(program_value).transpose()) {
        Ok(value) => record_value(snapshot, PROGRAM_SCOPE, value),
        Err(error) => record_program_error(root, snapshot, error),
    }
    Ok(())
}

fn record_program_error(root: &File, snapshot: &mut Snapshot, error: io::Error) {
    // 读取未完成时不为临时读错提供覆盖见证。
    if error.kind() != io::ErrorKind::WouldBlock
        && let Ok(Some(value)) = witness(root, PROGRAM_PATH)
    {
        snapshot.witnesses.insert((PROGRAM.into(), "program".into()), value);
    }
    snapshot.issues.push((PROGRAM.into(), "program".into(), format!("Cannot validate program sources ({})", error.kind())));
}

pub(in crate::server::metadata) fn capture(data: &Path, config: &Path, snapshot: &mut Snapshot) -> io::Result<()> {
    let Some((data, root)) = open_root(data)? else { return Ok(()) };
    if !capture_lock(&root, snapshot, ROOT_SCOPE)? {
        return Ok(());
    }
    // 在同一共享锁内观察总索引、账本和本地包，避免截取业务发布的中间态。
    capture_tree((&data, &root), config, snapshot)?;
    capture_program(&root, snapshot)?;
    game::capture(&root, GAME, snapshot)
}
