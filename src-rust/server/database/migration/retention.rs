//! 仅轮替有持久凭证的自动升级点；不认领同名前缀的历史文件。

use super::{DatabaseError, DatabaseResult, backup::verify_candidate};
use crate::server::{
    config::DATABASE_FILE,
    filesystem::{FileMark, descriptor, leaf_mark, remove_held_dir, valid_token},
    logging::{Event, Level},
};
use rusqlite::Connection;
use rustix::fs::{AtFlags, Dir, Mode, OFlags, RenameFlags, ResolveFlags, openat, openat2, renameat_with, unlinkat};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, BufReader, Read},
    os::unix::fs::MetadataExt,
};

pub(super) const STAGING_PREFIX: &str = ".ssmt4-before-migration-auto-";
pub(super) const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_POINTS: usize = 2;
const RECEIPT: &str = "auto-migration-v1.json";
const LOCAL: ResolveFlags = ResolveFlags::BENEATH.union(ResolveFlags::NO_XDEV).union(ResolveFlags::NO_SYMLINKS);
type Identity = (u64, u64);

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct OwnedPoint {
    name: String,
    root: Identity,
    directory: Identity,
    receipt: Identity,
    database: FileMark,
}

pub(super) fn record(parent: &File, (dir, name): (&File, &str), mark: FileMark) -> io::Result<()> {
    // 在核验后的暂存目录同步凭证，凭证与数据库一起无覆盖发布。
    let flags = OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = File::from(openat(dir, RECEIPT, flags, Mode::RUSR | Mode::WUSR)?);
    let proof = OwnedPoint {
        // 名称和三个 inode 共同绑定凭证，复制内容不能继承归属。
        name: name.into(),
        root: identity(parent)?,
        directory: identity(dir)?,
        receipt: identity(&file)?,
        database: persistent(mark),
    };
    serde_json::to_writer(&file, &proof)?;
    file.sync_all()?;
    dir.sync_all()
}

pub(super) fn rotate(parent: &File, (name, expected): (&OsStr, &Connection), max_bytes: u64) -> DatabaseResult<()> {
    let name = name.to_str().expect("自动备份目录名为 ASCII");
    let (retained, anchor) = read_owned(parent, name, name).map_err(|error| DatabaseError::new("核对新备份归属", error))?;
    let Ok(mut points) = older_points(parent, name) else {
        // 无法完整枚举旧点时放弃轮替，而不是依赖不完整的数量或占用。
        warn();
        return Ok(());
    };
    let budget = Budget {
        // 新锚点既算一个保留点也计入空间，块占用用宽整数累加。
        count: points.len() + 1,
        bytes: u128::from(anchor.database.allocated) + points.iter().map(|point| u128::from(point.database.allocated)).sum::<u128>(),
        max_bytes: u128::from(max_bytes),
    };
    if points.is_empty() || budget.fits() {
        return Ok(());
    }
    // 只以本次发布且再次通过 SQLite 独立核验的新点担保删除，不按名称猜测最后有效点。
    if persistent(verify_candidate(expected, &retained)?) != anchor.database {
        return Err(changed_anchor());
    }
    // 以修改时间和名称稳定排序，只删除到满足两个门槛为止。
    points.sort_unstable_by(|a, b| (a.database.changed, &a.name).cmp(&(b.database.changed, &b.name)));
    prune(parent, (&retained, &anchor), (points, budget))
}

struct Budget {
    count: usize,
    bytes: u128,
    max_bytes: u128,
}

impl Budget {
    fn fits(&self) -> bool {
        self.count <= MAX_POINTS && self.bytes <= self.max_bytes
    }
}

fn prune(parent: &File, (retained, anchor): (&File, &OwnedPoint), (points, mut budget): (Vec<OwnedPoint>, Budget)) -> DatabaseResult<()> {
    for point in points {
        if budget.fits() {
            break;
        }
        // 新点可能在上一次删除后被换掉；每个删除都需要同一个有效锚点。
        if !anchor.still_at(parent, (retained, &anchor.name))? {
            return Err(changed_anchor());
        }
        if discard(parent, &point).is_err() {
            // 不跨过一次未确认成功的删除继续轮替，上一份有效点仍可恢复。
            warn();
            break;
        }
        budget.count -= 1;
        budget.bytes -= u128::from(point.database.allocated);
    }
    Ok(())
}

fn changed_anchor() -> DatabaseError {
    DatabaseError::new("重新核验迁移前备份", "新备份已改变")
}

fn older_points(parent: &File, keep: &str) -> io::Result<Vec<OwnedPoint>> {
    let mut points = Vec::new();
    for entry in Dir::read_from(parent)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().to_str() else { continue };
        let Some(token) = name.strip_prefix(&STAGING_PREFIX[1..]) else { continue };
        if name == keep || !valid_token(token) {
            continue;
        }
        // 同名但无法核对归属的目录不是受管点，不纳入容量也不尝试清理。
        if let Ok((_, point)) = read_owned(parent, name, name) {
            points.push(point);
        }
    }
    Ok(points)
}

fn read_owned(parent: &File, leaf: &str, name: &str) -> io::Result<(File, OwnedPoint)> {
    let flags = OFlags::DIRECTORY | OFlags::CLOEXEC;
    let dir = File::from(openat2(parent, leaf, flags, Mode::empty(), LOCAL)?);
    // 私有权限和卷内路径必须先成立，才检查由程序发布的凭证。
    let info = dir.metadata()?;
    if info.uid() != rustix::process::geteuid().as_raw() || info.mode() & 0o077 != 0 {
        return Err(unowned());
    }
    let (_pinned_receipt, proof, receipt) = read_receipt(&dir)?;
    if proof.name != name || proof.root != identity(parent)? || proof.receipt != receipt || !proof.still_at(parent, (&dir, leaf))? {
        return Err(unowned());
    }
    only_expected_entries(&dir)?;
    Ok((dir, proof))
}

fn read_receipt(dir: &File) -> io::Result<(File, OwnedPoint, Identity)> {
    // 固定凭证的普通文件身份，避免读到挂载、符号链接、设备或管道。
    let pin = File::from(openat2(dir, RECEIPT, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), LOCAL)?);
    let metadata = pin.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 || metadata.len() > 2048 {
        return Err(unowned());
    }
    // 读取量同样设上限，避免凭证在 metadata 取样后增长。
    let proof = serde_json::from_reader(BufReader::new(File::open(descriptor(&pin))?.take(2048)))?;
    // 保留路径锚直到目录核对结束，凭证的 inode 在这段时间不能被回收。
    Ok((pin, proof, (metadata.dev(), metadata.ino())))
}

fn only_expected_entries(dir: &File) -> io::Result<()> {
    // 不把后来加入的材料当作备份的一部分，也不递归清理。
    for entry in Dir::read_from(dir)? {
        if !matches!(entry?.file_name().to_str(), Ok("." | ".." | RECEIPT | DATABASE_FILE)) {
            return Err(unowned());
        }
    }
    Ok(())
}

impl OwnedPoint {
    fn still_at(&self, parent: &File, (dir, leaf): (&File, &str)) -> io::Result<bool> {
        let named = leaf_mark(parent, leaf.as_ref())?;
        // 叶名和句柄都要匹配：已分离的目录即使仍能读取也不能担保删除。
        let attached = named.is_some_and(|mark| mark.directory && (mark.identity.0, mark.identity.1) == self.directory);
        let database = leaf_mark(dir, OsStr::new(DATABASE_FILE))?.map(persistent);
        Ok(attached && identity(dir)? == self.directory && database.as_ref() == Some(&self.database))
    }
}

fn discard(parent: &File, point: &OwnedPoint) -> io::Result<()> {
    let (dir, current) = read_owned(parent, &point.name, &point.name)?;
    if current != *point {
        return Err(unowned());
    }
    // 在只供本轮删除的隐藏名下再次辨认。中断剩下的目录不因前缀被后续轮替认领。
    let retired = format!(".retiring-{}", point.name);
    renameat_with(parent, &point.name, parent, &retired, RenameFlags::NOREPLACE)?;
    if !matches!(read_owned(parent, &retired, &point.name), Ok((_, found)) if found == *point) {
        // 改名后核对失败，尽量让目录回到原名；不能删除身份不明的内容。
        renameat_with(parent, &retired, parent, &point.name, RenameFlags::NOREPLACE)?;
        return Err(unowned());
    }
    unlinkat(&dir, DATABASE_FILE, AtFlags::empty())?;
    unlinkat(&dir, RECEIPT, AtFlags::empty())?;
    remove_held_dir(parent, retired.as_str(), &dir)?;
    parent.sync_all()
}

fn persistent(mut mark: FileMark) -> FileMark {
    // 挂载号每次挂载可能不同；同卷限制由每次固定路径时的 NO_XDEV 核对。
    mark.identity.2 = 0;
    mark
}

fn identity(file: &File) -> io::Result<Identity> {
    let info = file.metadata()?;
    Ok((info.dev(), info.ino()))
}

fn unowned() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "无法确认自动迁移备份归属")
}

fn warn() {
    Event::new(Level::Warning, ("database", "migration_backup_retention"), "自动迁移备份轮替未完成；新备份不受影响").record();
}

#[cfg(test)]
mod tests;
