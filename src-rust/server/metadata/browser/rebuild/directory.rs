//! 根目录的身份由布局与固定索引共同见证；档案读写和清理只从固定描述符进入。
use super::{PATH_BLOCKED, READBACK_FAILED, Targets, stale, verify_targets};
use crate::server::{
    filesystem::{clear_directory, descriptor, open_existing, remove_held_dir, volume},
    metadata::{
        browser::identity::{Profile, ProfileBinding, binding_key, profile_identity, same_attachment},
        invalid,
        witness::ObjectDirectory,
    },
};
use rusqlite::Connection;
use rustix::{
    fs::{AtFlags, Dir, FileType, Mode, OFlags, ResolveFlags, openat2, statat},
    io::Errno,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::CString,
    fs::{self, File, Metadata},
    io,
    os::unix::fs::MetadataExt,
    path::PathBuf,
};

// 只认本阶段生成的见证文件；不借现有窗口的 Electron 偏好存储进度。
pub(super) const TOKEN: &str = ".ssmt4-profile-rebuild";
// 挂载点是外部文件系统，即使设备号碰巧一样也不能当作同卷私有档案。
const LOCAL: ResolveFlags = ResolveFlags::NO_XDEV.union(ResolveFlags::NO_SYMLINKS);

// 绝对路径只复核活动布局；真正的目录操作始终从文件描述符开始。
pub(super) struct Root {
    path: PathBuf,
    pub(super) directory: File,
    pub(super) key: String,
    volume: String,
}

impl Root {
    // 固定根来自活动布局且已经存在；不在只读检测或失败重试中创建任何父级。
    pub(super) fn open_owned(path: PathBuf) -> io::Result<Self> {
        let directory = crate::server::task_cache::open_business_path(&path)?;
        let volume = volume::identify(&directory)?;
        let key = root_key(&directory.metadata()?, &volume)?;
        Ok(Self { path, directory, key, volume })
    }

    // 根的 inode 被换过就会落到不同键，不扫描旧键寻找可以接管的绑定。
    pub(super) fn binding(&self, db: &Connection, objects: &ObjectDirectory) -> io::Result<Option<String>> {
        Ok(ProfileBinding::load(&self.directory, db, objects)?.expected)
    }

    pub(super) fn original(&self, name: &str) -> io::Result<Option<Original>> {
        self.private_profile(name)?.map(|profile| profile.original()).transpose()
    }

    // 耗时预检后再验证活动名称仍指向固定的根，拒绝在被移走的根下发布。
    pub(super) fn attached(&self) -> io::Result<()> {
        let live = open_existing(&self.path)?;
        let key = root_key(&live.metadata()?, &self.volume)?;
        if key == self.key && same_attachment(&self.directory, &live)? { Ok(()) } else { Err(stale()) }
    }

    // 不打开外部挂载、链接或其他用户可改写的档案。
    pub(super) fn private_profile(&self, name: &str) -> io::Result<Option<Pinned>> {
        let flags = OFlags::DIRECTORY | OFlags::RDONLY | OFlags::CLOEXEC;
        let opened = openat2(&self.directory, name, flags, Mode::empty(), LOCAL);
        let directory = match opened {
            Ok(fd) => File::from(fd),
            Err(Errno::NOENT) => return Ok(None),
            Err(error) => return Err(invalid(format!("{PATH_BLOCKED}：{error}"))),
        };
        let meta = directory.metadata()?;
        if !owned(&meta) || meta.mode() & 0o022 != 0 {
            return Err(invalid(PATH_BLOCKED));
        }
        Ok(Some(Pinned { directory, identity: profile_identity(&self.volume, meta.ino()), path: self.path.join(name) }))
    }

    pub(super) fn discard(&self, name: &str, staged: &Pinned) -> io::Result<()> {
        // 有正常退出机会时只清空本轮持有的暂存；断电遗留或被换名的目录不认领。
        let named = self.private_profile(name)?.ok_or_else(stale)?;
        if named.identity != staged.identity {
            return Err(stale());
        }
        clear_directory(&staged.directory)?;
        remove_held_dir(&self.directory, name, &staged.directory)
    }
}

fn owned(meta: &Metadata) -> bool {
    meta.uid() == rustix::process::getuid().as_raw()
}

// 原根必须可读可进入，且其他用户不能替换我们在其中暂存的名字。
fn root_key(meta: &Metadata, volume: &str) -> io::Result<String> {
    if !owned(meta) || meta.mode() & 0o522 != 0o500 {
        return Err(invalid(PATH_BLOCKED));
    }
    Ok(binding_key(volume, meta.ino()))
}

// 工作进程使用固定的目录 FD；暂存名或活动名只用于复核。
pub(super) struct Pinned {
    pub(super) directory: File,
    pub(super) identity: String,
    path: PathBuf,
}

impl Pinned {
    pub(super) fn profile(&self) -> io::Result<Profile> {
        Ok(Profile::staged(self.path.clone(), self.identity.clone(), self.directory.try_clone()?))
    }

    pub(super) fn original(&self) -> io::Result<Original> {
        let mut digest = Sha256::new();
        let stat = self.directory.metadata()?;
        // 顶层目录的 ctime 会在归档换名时改变；子项和顶层 mtime 不受换名影响。
        digest.update(serde_json::to_vec(&(stat.mode(), stat.mtime(), stat.mtime_nsec()))?);
        let empty = stamp_tree(&self.directory, &mut digest)?;
        Ok(Original { identity: self.identity.clone(), stamp: crate::checksum::hex(digest.finalize()), empty })
    }

    pub(super) fn verify(&self, targets: &Targets, installed: bool) -> io::Result<()> {
        if targets.is_empty() {
            return self.verify_empty();
        }
        verify_targets(&self.profile()?, targets, installed)
    }

    // 未登记来源的空档案不调用 Chromium；见证文件之外也不能出现来历未知的数据。
    fn verify_empty(&self) -> io::Result<()> {
        for entry in fs::read_dir(descriptor(&self.directory))? {
            if entry?.file_name() != TOKEN {
                return Err(invalid(READBACK_FAILED));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Original {
    pub identity: String,
    stamp: String,
    pub empty: bool,
}

// 指纹参与确认而非归属判断。目录逐级固定，元数据可检测值与无关文件的并发变化。
fn stamp_tree(dir: &File, digest: &mut Sha256) -> io::Result<bool> {
    let mut names = Dir::read_from(dir)?.filter_map(stamped_name).collect::<Result<Vec<_>, _>>()?;
    // readdir 顺序不是证据；只让目录项及其身份参与确认。
    names.sort_unstable();
    for name in &names {
        stamp_entry(dir, name.as_c_str(), digest)?;
    }
    digest.update(b"]");
    Ok(names.is_empty())
}

fn stamped_name(entry: Result<rustix::fs::DirEntry, Errno>) -> Option<Result<CString, Errno>> {
    match entry {
        Ok(entry) if matches!(entry.file_name().to_bytes(), b"." | b"..") => None,
        other => Some(other.map(|entry| entry.file_name().to_owned())),
    }
}

fn stamp_entry(dir: &File, name: &std::ffi::CStr, digest: &mut Sha256) -> io::Result<()> {
    // O_PATH 不打开管道或设备；O_NOFOLLOW 只取得链接自身的身份。
    let flags = OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let file = File::from(openat2(dir, name, flags, Mode::empty(), LOCAL)?);
    let stat = file.metadata()?;
    let times = (stat.mtime(), stat.mtime_nsec(), stat.ctime(), stat.ctime_nsec());
    digest.update(serde_json::to_vec(&(name.to_bytes(), stat.ino(), stat.mode(), stat.len(), times))?);
    if stat.is_dir() {
        let directory = File::open(descriptor(&file))?;
        stamp_tree(&directory, digest)?;
    }
    Ok(())
}

// 新档案文件及目录先同步再写日志；不跟 Chromium 生成的链接或同卷外部挂载。
pub(super) fn sync_tree(dir: &File) -> io::Result<()> {
    for entry in Dir::read_from(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        if !matches!(name.to_bytes(), b"." | b"..") {
            sync_entry(dir, name)?;
        }
    }
    dir.sync_all()
}

fn sync_entry(dir: &File, name: &std::ffi::CStr) -> io::Result<()> {
    let stat = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NONBLOCK;
    match FileType::from_raw_mode(stat.st_mode) {
        FileType::Symlink => Ok(()),
        FileType::Directory => sync_tree(&File::from(openat2(dir, name, flags | OFlags::DIRECTORY, Mode::empty(), LOCAL)?)),
        FileType::RegularFile if stat.st_nlink == 1 => File::from(openat2(dir, name, flags, Mode::empty(), LOCAL)?).sync_all(),
        _ => Err(invalid("Chromium 暂存目录包含未知条目")),
    }
}
