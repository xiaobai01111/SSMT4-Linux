//! 保留策略在调用方的目录独占锁内执行，删除前仍须取得分片的文件锁。

use super::{bundle, managed, open_private, private_file};
use crate::server::{
    filesystem::{FileMark, Isolation, descriptor, leaf_mark},
    logging::storage_policy::StoragePolicy,
};
use rustix::{
    fs::{FlockOperation, flock},
    io::Errno,
};
use std::{
    ffi::OsStr,
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    time::{Duration, SystemTime},
};

const MAX_BUNDLES: u64 = 5;
// 预留值只描述下一次文本写入；新 ZIP 的名额和长度另算。
type Reservation = (u64, u64);

#[derive(Default)]
// 原件替换为 ZIP 时分别更新两类数量；不得用一个文件数同时限制两类。
struct Usage {
    plain: u64,
    archives: u64,
    bytes: u64,
}

impl Usage {
    fn add(&mut self, (plain, archives, bytes): (u64, u64, u64)) {
        (self.plain, self.archives, self.bytes) = (self.plain + plain, self.archives + archives, self.bytes.saturating_add(bytes));
    }
}

// 仅总容量与过期策略覆盖两种受管文件，旧版格式不归此处维护。
struct Limits {
    plain: u64,
    bytes: u64,
    expires: Option<SystemTime>,
    compress: bool,
}

impl Limits {
    fn new(policy: StoragePolicy) -> Self {
        // 一轮维护使用同一个过期边界，逐卷扫描期间不会改变回收资格。
        let days = policy.max_days();
        let expires = (days != 0).then(|| SystemTime::now() - Duration::from_secs(days * 86_400));
        Self { plain: policy.max_files(), bytes: policy.max_total_bytes(), expires, compress: policy.compress }
    }

    fn fits(&self, usage: &Usage) -> bool {
        !self.over_text(usage) && self.fits_archives(usage)
    }

    fn over_text(&self, usage: &Usage) -> bool {
        self.plain != 0 && usage.plain > self.plain
    }

    fn over_bytes(&self, usage: &Usage) -> bool {
        self.bytes != 0 && usage.bytes > self.bytes
    }

    fn fits_archives(&self, usage: &Usage) -> bool {
        usage.archives <= MAX_BUNDLES && !self.over_bytes(usage)
    }

    fn expired(&self, modified: SystemTime) -> bool {
        self.expires.is_some_and(|cutoff| modified <= cutoff)
    }

    fn evict_text(&self, usage: &Usage, file: &Candidate) -> bool {
        // 若只缺文本名额，保留可组包的卷；等待其他活跃卷关闭再归档。
        let grouped = self.compress && self.plain >= bundle::MEMBER_COUNT as u64;
        let cannot_pack = !grouped || file.bytes > bundle::MAX_MEMBER_BYTES;
        self.expired(file.modified) || self.over_bytes(usage) || (self.over_text(usage) && cannot_pack)
    }
}

pub(super) fn maintain(dir: &File, policy: StoragePolicy, reserve: Reservation) -> io::Result<()> {
    let limits = Limits::new(policy);
    let mut inventory = Inventory::scan(dir)?;
    // 先尝试组包，再回收文本；否则第十份会在归档前被文件数限制删除。
    if policy.compress {
        while pack_next(&mut inventory, dir, &limits)? {
            // 发布可能同时删旧包和多个原件，重新读取已实际提交的状态。
            inventory = Inventory::scan(dir)?;
        }
    }
    inventory.admit(dir, &limits, reserve)
}

fn pack_next(inventory: &mut Inventory, dir: &File, limits: &Limits) -> io::Result<bool> {
    if inventory.usage.plain < bundle::MEMBER_COUNT as u64 {
        return Ok(false);
    }
    inventory.sort_oldest();
    let (sources, bytes) = inventory.sources(dir, limits)?;
    if sources.len() != bundle::MEMBER_COUNT {
        return Ok(false);
    }
    // 等归档取到实际编码长度再预留，避免用未压缩的长度拒绝本可容纳的包。
    bundle::publish(dir, &sources, |size| inventory.reserve_archive(dir, limits, (bytes, size)))?;
    Ok(true)
}

pub(super) fn prune(dir: &File, policy: StoragePolicy, reserve: Reservation) -> io::Result<()> {
    let mut inventory = Inventory::scan(dir)?;
    inventory.admit(dir, &Limits::new(policy), reserve)
}

fn check_space(fits: bool) -> io::Result<()> {
    if fits {
        return Ok(());
    }
    Err(io::Error::new(io::ErrorKind::StorageFull, "日志存储已达到配置上限"))
}

struct Inventory {
    usage: Usage,
    files: Vec<Candidate>,
}

impl Inventory {
    fn scan(dir: &File) -> io::Result<Self> {
        let mut result = Self { usage: Usage::default(), files: Vec::new() };
        let entries = fs::read_dir(descriptor(dir))?;
        for entry in entries {
            let Some((name, meta)) = managed(entry?)? else {
                continue;
            };
            // 旧版单卷 gzip 仍可查看，但不归此策略计量或回收。
            if name.ends_with(".gz") {
                continue;
            }
            result.push(name, &meta)?;
        }
        Ok(result)
    }

    fn admit(&mut self, dir: &File, limits: &Limits, reserve: Reservation) -> io::Result<()> {
        let (plain, bytes) = reserve;
        // 无法容纳单次预留时直接拒绝，不为必然失败的写入清空历史。
        check_space(limits.fits(&Usage { plain, bytes, archives: 0 }))?;
        self.usage.add((plain, 0, bytes));
        let fits = self.prune(dir, limits)?;
        // 关闭时可能仍有其他写者持锁；只有新增数据必须拒绝超额。
        check_space(fits || reserve == (0, 0))
    }

    fn push(&mut self, name: String, meta: &Metadata) -> io::Result<()> {
        // 活跃文件也参与计量；只有回收时才尝试获取独占锁。
        let archived = bundle::is_name(&name);
        let bytes = meta.len();
        self.usage.add((u64::from(!archived), u64::from(archived), bytes));
        self.files.push(Candidate { name, archived, modified: meta.modified()?, bytes, stamp: stamp(meta) });
        Ok(())
    }

    fn sort_oldest(&mut self) {
        // 归档写者保留最后成员的 mtime，和文本卷共用这一顺序。
        self.files.sort_unstable_by(|a, b| a.modified.cmp(&b.modified).then_with(|| a.name.cmp(&b.name)));
    }

    fn sources(&self, dir: &File, limits: &Limits) -> io::Result<(Vec<bundle::Source>, u64)> {
        let mut sources = Vec::with_capacity(bundle::MEMBER_COUNT);
        let mut bytes = 0;
        // 找不到足够的已关闭卷时直接释放这一批锁，不发布半满包。
        for candidate in &self.files {
            if candidate.archived || limits.expired(candidate.modified) || candidate.bytes > bundle::MAX_MEMBER_BYTES {
                continue;
            }
            let Some((file, mark)) = candidate.lock(dir)? else {
                continue;
            };
            bytes += candidate.bytes;
            sources.push(bundle::Source { name: candidate.name.clone(), file, mark });
            if sources.len() == bundle::MEMBER_COUNT {
                break;
            }
        }
        Ok((sources, bytes))
    }

    fn reserve_archive(&mut self, dir: &File, limits: &Limits, (source_bytes, encoded): (u64, u64)) -> io::Result<()> {
        // 以发布并替换原件后的容量计；只回收旧包，不能动本次正在打包的文件。
        // 如果用户刚收紧配额，允许逐包降低已有超额，不允许让超额变大。
        let capacity = if limits.bytes == 0 { 0 } else { limits.bytes.max(self.usage.bytes) };
        self.usage.bytes = self.usage.bytes.saturating_sub(source_bytes);
        self.usage.add((0, 1, encoded));
        let limit = Limits { plain: 0, bytes: capacity, ..*limits };
        check_space(self.prune_archives(dir, &limit)?)
    }

    fn prune(&mut self, dir: &File, limits: &Limits) -> io::Result<bool> {
        if limits.fits(&self.usage) && limits.expires.is_none() {
            return Ok(true);
        }
        self.sort_oldest();
        // 先回收旧归档以腾出共享容量，避免提前删除仍可使用的文本卷。
        self.prune_archives(dir, limits)?;
        // 清理 ZIP 后仍可能只缺文本名额，不能把包数量当成文本数量。
        for file in self.files.iter().filter(|file| !file.archived) {
            if limits.fits(&self.usage) && !limits.expired(file.modified) {
                break;
            }
            if !limits.evict_text(&self.usage, file) {
                continue;
            }
            if file.remove_if_closed(dir)? {
                self.usage.plain -= 1;
                self.usage.bytes -= file.bytes;
            }
        }
        Ok(limits.fits(&self.usage))
    }

    fn prune_archives(&mut self, dir: &File, limits: &Limits) -> io::Result<bool> {
        // ZIP 个数有独立上限；总量紧张时优先回收最旧的 ZIP。
        for archive in self.files.iter().filter(|file| file.archived) {
            if limits.fits_archives(&self.usage) && !limits.expired(archive.modified) {
                break;
            }
            if archive.remove_if_closed(dir)? {
                self.usage.archives -= 1;
                self.usage.bytes -= archive.bytes;
            }
        }
        Ok(limits.fits_archives(&self.usage))
    }
}

struct Candidate {
    name: String,
    archived: bool,
    modified: SystemTime,
    bytes: u64,
    stamp: (u64, u64, i64, i64),
}

impl Candidate {
    fn lock(&self, dir: &File) -> io::Result<Option<(File, FileMark)>> {
        let file = match open_private(dir, &self.name) {
            Ok((file, _)) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        // 活动文件计入用量，但不能等它退出或尝试删除。
        if !try_exclusive(&file)? {
            return Ok(None);
        }
        // 取得锁后才复核扫描快照，跳过期间换绑或被重新写入的对象。
        let current = file.metadata()?;
        if !private_file(&current) || stamp(&current) != self.stamp {
            return Ok(None);
        }
        let mark = FileMark::capture(&file)?;
        Ok(Some((file, mark)))
    }

    fn remove_if_closed(&self, dir: &File) -> io::Result<bool> {
        let Some((_file, mark)) = self.lock(dir)? else {
            return Ok(false);
        };
        // 固定 inode 的锁必须持有到删除操作完成。
        remove_verified(dir, &self.name, &mark)
    }
}

fn stamp(meta: &Metadata) -> (u64, u64, i64, i64) {
    // 设备与 inode 用于识别换绑，ctime 同时拒绝扫描后改写或变更权限的对象。
    (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec())
}

pub(super) fn try_exclusive(file: &File) -> io::Result<bool> {
    match flock(file, FlockOperation::NonBlockingLockExclusive) {
        Ok(()) => Ok(true),
        Err(Errno::WOULDBLOCK) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(super) fn remove_verified(dir: &File, name: &str, expected: &FileMark) -> io::Result<bool> {
    let slot = Isolation::reserve(dir)?;
    let result = isolate_remove((dir, &slot), OsStr::new(name), expected);
    // 只移除空隔离目录；若还原遇到新占位，保留被换入的对象，不递归清理。
    let cleanup = slot.finish();
    result.and_then(|removed| cleanup.map(|()| removed))
}

fn isolate_remove((dir, slot): (&File, &Isolation<'_>), name: &OsStr, expected: &FileMark) -> io::Result<bool> {
    if leaf_mark(dir, name)?.as_ref() != Some(expected) {
        return Ok(false);
    }
    match slot.take(name) {
        Ok(()) => discard_moved(slot, name, expected),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn discard_moved(slot: &Isolation<'_>, name: &OsStr, expected: &FileMark) -> io::Result<bool> {
    // 改名前后复核固定对象。核对和改名之间的换绑只能被还原，不能被丢弃。
    let result = match slot.body() {
        Ok(Some(moved)) if expected.after_rename(&moved) => match slot.discard(&moved) {
            Ok(()) => return Ok(true),
            Err(error) => Err(error),
        },
        Ok(_) => Ok(false),
        Err(error) => Err(error),
    };
    slot.restore(name)?;
    result
}
