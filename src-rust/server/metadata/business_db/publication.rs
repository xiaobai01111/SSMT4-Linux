//! 替换库与原件停在同一卷；清单记录已核验的前后态，不从现场生成第三种状态。

use super::{DATABASE_FILE, directory, identity, invalid};
use crate::server::{
    filesystem::descriptor,
    metadata::{configuration, plan::ReadOnly},
};
use rustix::{
    fs::{AtFlags, FileType, RenameFlags, StatxFlags, renameat_with, statat, statx},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

// 主库放在首项；后续日志都须保全，SHM 独立于已提交值判断。
pub(super) const FILES: [&str; 4] = [DATABASE_FILE, "ssmt4.sqlite3-wal", "ssmt4.sqlite3-shm", "ssmt4.sqlite3-journal"];
pub(super) const NAME_BYTES: usize = 12;
pub(super) const PREFIX: &str = ".ssmt4-recovery-db-";
pub(super) const ORIGINAL: &str = "original";
pub(super) const REPLACEMENT: &str = "replacement.sqlite3";
const MANIFEST: &str = "publish.json";

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
// inode 判断同一对象，大小和时间用于发现写入；发布还须按字节比对摘要。
#[serde(deny_unknown_fields)]
pub(super) struct Mark {
    volume: u64,
    inode: u64,
    pub(super) size: u64,
    seconds: i64,
    nanos: i64,
}

impl Mark {
    pub(super) fn identity(self) -> (u64, u64) {
        (self.volume, self.inode)
    }
}

#[derive(Clone, Copy)]
pub(super) struct MainFile {
    mark: Mark,
    pub(super) birth: Option<(i64, u32)>,
}

impl MainFile {
    pub(super) fn inspect(root: &File, mark: Mark) -> io::Result<Self> {
        // 查询目录项而不打开主库，避免释放进程已有的 SQLite 文件锁。
        let fields = StatxFlags::TYPE | StatxFlags::INO;
        let info = statx(root, DATABASE_FILE, AtFlags::SYMLINK_NOFOLLOW, fields | StatxFlags::BTIME)?;
        let volume = libc::makedev(info.stx_dev_major, info.stx_dev_minor);
        if info.stx_mask & fields.bits() != fields.bits()
            || FileType::from_raw_mode(info.stx_mode.into()) != FileType::RegularFile
            || (volume, info.stx_ino) != mark.identity()
        {
            return Err(invalid("业务库身份已改变"));
        }
        // 文件系统不提供创建时间时，仍核对固定目录里的设备号和 inode。
        let birth = (info.stx_mask & StatxFlags::BTIME.bits() != 0).then_some((info.stx_btime.tv_sec, info.stx_btime.tv_nsec));
        Ok(Self { mark, birth })
    }

    pub(super) fn identity(self) -> (u64, u64) {
        self.mark.identity()
    }

    pub(super) fn verify(self, root: &File) -> io::Result<()> {
        if Self::inspect(root, self.mark)?.birth != self.birth {
            return Err(invalid("业务库身份已改变"));
        }
        Ok(())
    }
}

pub(super) type Group = [Option<Mark>; FILES.len()];

pub(super) fn mark(dir: &File, name: &str) -> io::Result<Option<Mark>> {
    // 查询目录项即可；额外打开再关闭主库描述符可能释放本进程的 SQLite 锁。
    let m = match statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(m) if FileType::from_raw_mode(m.st_mode) == FileType::RegularFile => m,
        Ok(_) => return Err(invalid("主库或随附日志不是普通文件")),
        Err(Errno::NOENT) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(Some(Mark {
        volume: m.st_dev as u64,
        inode: m.st_ino as u64,
        size: m.st_size.try_into().map_err(|_| invalid("SQLite 文件大小无效"))?,
        seconds: m.st_mtime as i64,
        nanos: m.st_mtime_nsec as i64,
    }))
}

pub(super) fn group(dir: &File) -> io::Result<Group> {
    let mut result = [None; FILES.len()];
    for (slot, name) in result.iter_mut().zip(FILES) {
        *slot = mark(dir, name)?;
    }
    Ok(result)
}

pub(super) fn core_changed(before: &Group, after: &Group) -> bool {
    // 只读连接可能更新 WAL 的共享内存，不应改动已提交的主库或日志。
    [0, 1, 3].iter().any(|&i| before[i] != after[i])
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Journal {
    version: u32,
    parent: (u64, u64),
    // 缺失项也属于前态，避免续作把事后新出现的日志当成原件。
    original: Group,
    hashes: [Option<String>; FILES.len()],
    replacement: Mark,
    replacement_hash: String,
}

fn hash(dir: &File, name: &str) -> io::Result<Option<String>> {
    configuration::file_witness(dir, OsStr::new(name))
}

// 每个摘要都对应同一次文件组预检，不能混用名称相同的另一代文件。
fn group_hashes(root: &File, actual: &Group) -> io::Result<[Option<String>; FILES.len()]> {
    let mut hashes = [const { None }; FILES.len()];
    for (i, name) in FILES.into_iter().enumerate() {
        hashes[i] = hash(root, name)?;
        if hashes[i].is_some() != actual[i].is_some() {
            return Err(invalid("准备数据库保全时原件位置发生变化"));
        }
    }
    if group(root)? != *actual {
        return Err(invalid("准备数据库保全时原件发生变化"));
    }
    Ok(hashes)
}

// 暂存同样是待发布状态，记录的是候选与原件双方的实际身份。
pub(super) fn write_journal(staged: &File, root: &File, before: Group) -> io::Result<()> {
    let work = descriptor(staged);
    let replacement = mark(staged, REPLACEMENT)?.ok_or_else(|| invalid("数据库暂存副本消失"))?;
    let original = group(root)?;
    // SQLite 连接可能更新 SHM；主库、WAL 或回滚日志变化则报告过期。
    if core_changed(&before, &original) {
        return Err(invalid("准备期间数据库或随附日志已变化；请重新校验"));
    }
    let hashes = group_hashes(root, &original)?;
    let replacement_hash = hash(staged, REPLACEMENT)?.ok_or_else(|| invalid("数据库暂存副本消失"))?;
    let journal = Journal { version: 1, parent: identity(root)?, original, hashes, replacement, replacement_hash };
    let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(work.join(MANIFEST))?;
    // 先同步清单和目录，调用者拿到发布标识时才有可恢复的前态证据。
    serde_json::to_writer(&mut file, &journal)?;
    file.sync_all()?;
    directory(&work.join(ORIGINAL))?.sync_all()?;
    staged.sync_all()?;
    root.sync_all()
}

fn validate_private(dir: &File) -> io::Result<()> {
    // 恢复标识不赋予权限：每次续作都重新确认保全目录仍是私有的。
    let info = dir.metadata()?;
    if info.mode() & 0o077 != 0 || info.uid() != rustix::process::geteuid().as_raw() {
        return Err(invalid("数据库保全目录不再属于当前用户"));
    }
    Ok(())
}

fn read_journal(root: &File, staged: &File) -> io::Result<Journal> {
    validate_private(staged)?;
    let manifest = configuration::raw_file(staged, OsStr::new(MANIFEST))?.ok_or_else(|| invalid("数据库发布清单缺失"))?;
    // 限定清单尺寸与版本；未知清单不得解释为一个可以补造的前态。
    if manifest.metadata()?.len() > 4096 {
        return Err(invalid("数据库发布清单大小无效"));
    }
    let journal: Journal = serde_json::from_reader(manifest)?;
    if journal.version != 1 {
        return Err(invalid("数据库发布清单版本不兼容"));
    }
    // 保全目录必须和活动库在同一卷，才能按清单执行原子改名。
    if journal.parent != identity(root)? || journal.parent.0 != identity(staged)?.0 {
        return Err(invalid("数据库发布位置身份已改变"));
    }
    Ok(journal)
}

// 按前态或后态核对替换候选；inode 仍匹配也不能跳过摘要校验。
fn check_candidate(root: &File, staged: &File, journal: &Journal) -> io::Result<(bool, bool)> {
    let after = mark(root, DATABASE_FILE)? == Some(journal.replacement);
    let staged_inode = mark(staged, REPLACEMENT)?;
    // 硬链接已发布但尚未清理暂存名也是合法中间态，两处必须指向同一文件。
    let valid = match staged_inode {
        Some(inode) => inode == journal.replacement,
        None => after,
    };
    if !valid {
        return Err(invalid("暂存数据库不再匹配发布清单"));
    }
    let (candidate, name) = if after { (root, DATABASE_FILE) } else { (staged, REPLACEMENT) };
    if hash(candidate, name)?.as_deref() != Some(journal.replacement_hash.as_str()) {
        return Err(invalid("数据库替换副本摘要已改变"));
    }
    Ok((after, staged_inode.is_some()))
}

struct Originals<'a> {
    active: &'a File,
    archive: File,
}

impl Originals<'_> {
    fn plan(&self, journal: &Journal, after: bool) -> io::Result<[bool; FILES.len()]> {
        let active = group(self.active)?;
        let archived = group(&self.archive)?;
        let mut moves = [false; FILES.len()];
        for (index, needed) in moves.iter_mut().enumerate() {
            // 主库已发布时，首项只能属于保全位置，不能把替换库当待移动原件。
            let live = if index == 0 && after { None } else { active[index] };
            *needed = need_move((journal.original[index], live, archived[index]), after)?;
            let location = if *needed { self.active } else { &self.archive };
            check_original_hash(journal, index, location)?;
        }
        Ok(moves)
    }

    fn preserve(&self, moves: [bool; FILES.len()]) -> io::Result<()> {
        // 每次移动都同步源目录和目的目录，重启时可以逐项判定是否已经保全。
        for (name, _) in FILES.into_iter().zip(moves).filter(|(_, needed)| *needed) {
            renameat_with(self.active, name, &self.archive, name, RenameFlags::NOREPLACE)
                .map_err(|error| ReadOnly::Config.classify(error.into()))?;
            self.archive.sync_all()?;
            self.active.sync_all()?;
        }
        Ok(())
    }
}

fn need_move(files: (Option<Mark>, Option<Mark>, Option<Mark>), after: bool) -> io::Result<bool> {
    match files {
        (None, None, None) => Ok(false),
        // 已发布替换库后，原有随附文件也必须在保全目录，不能再从现场补收。
        (Some(old), Some(current), None) if current == old && !after => Ok(true),
        (Some(old), None, Some(saved)) if saved == old => Ok(false),
        _ => Err(invalid("数据库或随附日志与发布前态、后态均不匹配")),
    }
}

fn check_original_hash(journal: &Journal, index: usize, location: &File) -> io::Result<()> {
    // 清单只允许声明本程序核验过的原件，缺少摘要时不能移动文件。
    match (&journal.hashes[index], journal.original[index]) {
        (Some(expected), _) if hash(location, FILES[index])?.as_ref() == Some(expected) => Ok(()),
        (Some(_), _) => Err(invalid("数据库原件或随附日志摘要已改变")),
        (None, Some(_)) => Err(invalid("数据库原件缺少摘要")),
        (None, None) => Ok(()),
    }
}

pub(super) fn publish_with(root: &File, staged: &File, before: impl FnOnce(&File, &OsStr) -> io::Result<()>) -> io::Result<(u64, u64)> {
    let journal = read_journal(root, staged)?;
    let archive = directory(&descriptor(staged).join(ORIGINAL))?;
    validate_private(&archive)?;
    let originals = Originals { active: root, archive };
    let (after, staged_present) = check_candidate(root, staged, &journal)?;
    let moves = originals.plan(&journal, after)?;
    if !after {
        ReadOnly::Config.check(root)?;
    }
    // 整组身份与摘要通过后，才恢复数据库引用的外部校验文件。
    let (parent, leaf) = if after { (root, DATABASE_FILE) } else { (staged, REPLACEMENT) };
    before(parent, OsStr::new(leaf))?;
    // 外部安装证据或候选的整库回读可能耗时；不能用回读之前的原件检验结果移动文件。
    if check_candidate(root, staged, &journal)? != (after, staged_present) || originals.plan(&journal, after)? != moves {
        return Err(invalid("核验期间数据库或原件发生变化"));
    }
    originals.preserve(moves)?;
    // 同卷硬链接原子创建新主库；如果目标被第三方占用，不能悄悄覆盖。
    if !after {
        fs::hard_link(descriptor(staged).join(REPLACEMENT), descriptor(root).join(DATABASE_FILE))
            .map_err(|error| ReadOnly::Config.classify(error))?;
        root.sync_all()?;
    }
    if staged_present {
        // 只有根目录同步成功，才删除用于中断恢复的暂存名。
        fs::remove_file(descriptor(staged).join(REPLACEMENT))?;
        staged.sync_all()?;
    }
    Ok(journal.replacement.identity())
}

pub(in crate::server::metadata) fn resume_with(
    root: &File,
    id: &str,
    before: impl FnOnce(&File, &OsStr) -> io::Result<()>,
) -> io::Result<(u64, u64)> {
    // 上层只交付单个本程序标识，不接收路径组件或任意暂存位置。
    let valid =
        id.strip_prefix(PREFIX).is_some_and(|tail| tail.len() == NAME_BYTES && tail.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    if !valid {
        return Err(invalid("数据库发布标识无效"));
    }
    let staged = directory(&descriptor(root).join(id))?;
    publish_with(root, &staged, before)
}
