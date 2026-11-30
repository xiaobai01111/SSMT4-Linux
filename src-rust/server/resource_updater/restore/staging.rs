//! 暂存树与游戏写入缓存均由缓存区内的租约授权回收，不能按前缀清扫目录。

use super::{Disk, invalid};
use crate::server::{
    filesystem::{clear_directory, descriptor, remove_held_dir, write_at},
    resource_updater::cache::{self, RESTORE as RECORD},
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2, renameat};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Write},
    os::unix::fs::MetadataExt,
};
use tempfile::Builder;

const PREFIX: &str = ".resource-restore-";
const FLAGS: OFlags = OFlags::DIRECTORY.union(OFlags::NOFOLLOW).union(OFlags::CLOEXEC);

#[derive(Serialize, Deserialize)]
struct Directory {
    name: String,
    device: u64,
    inode: u64,
}

impl Directory {
    fn allocate_in_cache(cache: &File) -> io::Result<(Self, File)> {
        // 立即取消按路径递归析构：错误时至多保留空目录，不能误删同名替代物。
        let path = Builder::new().prefix(PREFIX).rand_bytes(16).tempdir_in(descriptor(cache))?.keep();
        let name = path.file_name().and_then(|name| name.to_str()).ok_or_else(|| invalid("暂存目录缺少随机名字"))?;
        // 名字只用于在缓存区内定位；
        // 后续清理授权锁定这个已打开目录的设备号和 inode。
        let file = File::from(openat2(cache, name, FLAGS, Mode::empty(), ResolveFlags::NO_XDEV)?);
        let meta = file.metadata()?;
        Ok((Self { name: name.to_owned(), device: meta.dev(), inode: meta.ino() }, file))
    }

    fn validate(&self) -> io::Result<()> {
        // 即使恢复记录损坏，操作数也只能是缓存区内单一随机目录名。
        let suffix = self.name.strip_prefix(PREFIX).unwrap_or("");
        if suffix.len() != 16 || !suffix.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid("恢复暂存的目录名无效"));
        }
        Ok(())
    }

    fn owned_directory(&self, cache: &File) -> io::Result<Option<File>> {
        // 路径消失可能表示上次已发布。
        // 同名普通文件或链接则从未属于这个恢复任务。
        let fd = match openat2(cache, self.name.as_str(), FLAGS, Mode::empty(), ResolveFlags::NO_XDEV) {
            Ok(fd) => File::from(fd),
            Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR | rustix::io::Errno::LOOP) => {
                return Ok(None);
            }
            Err(error) => return Err(error.into()),
        };
        let meta = fd.metadata()?;
        Ok(((meta.dev(), meta.ino()) == (self.device, self.inode)).then_some(fd))
    }

    fn reclaim(&self, cache: &File) -> io::Result<()> {
        let Some(directory) = self.owned_directory(cache)? else {
            return Ok(());
        };
        // 不接管仍被下载者锁住的目录，目录被换名后也绝不遍历替代物。
        directory.try_lock().map_err(|err| {
            let err = io::Error::from(err);
            io::Error::new(err.kind(), format!("锁定待回收目录 {}：{err}", self.name))
        })?;
        clear_directory(&directory)?;
        remove_held_dir(cache, self.name.as_str(), &directory)
    }
}

#[derive(Serialize, Deserialize)]
struct Claim {
    tree: Directory,
    scratch: Directory,
}

impl Claim {
    fn load(cache: &File) -> io::Result<Option<Self>> {
        const LIMIT: u64 = 4096;
        let Some(file) = cache::open_record(cache, RECORD, LIMIT)? else {
            return Ok(None);
        };
        // 打开时的长度只是快照，多读一个字节才能发现读入期间增长的租约。
        let mut bytes = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > LIMIT {
            return Err(invalid("恢复租约超过大小限制"));
        }
        let claim: Self = serde_json::from_slice(&bytes).map_err(invalid)?;
        // 先核对两份名字，再允许任何删除，避免后半份损坏时只清掉前半份。
        claim.tree.validate()?;
        claim.scratch.validate()?;
        Ok(Some(claim))
    }

    fn clear(&self, cache: &File) -> io::Result<()> {
        self.tree.reclaim(cache)?;
        self.scratch.reclaim(cache)?;
        // 先持久化清理结果，再删除恢复凭据；任何中断均可幂等重试。
        cache.sync_all()?;
        cache::remove_record(cache, RECORD)
    }
}

pub(in crate::server::resource_updater) fn reap_returned(disk: &Disk) -> io::Result<()> {
    reap(&disk.cache()?)
}

pub(in crate::server::resource_updater) fn staged_dirs(cache: &File) -> io::Result<Vec<(String, File)>> {
    let mut result = Vec::new();
    // 只有已登记 inode 属于恢复任务，不能把相同随机前缀下的旁文件纳入恢复租约。
    if let Some(claim) = Claim::load(cache)? {
        for directory in [claim.tree, claim.scratch] {
            if let Some(held) = directory.owned_directory(cache)? {
                result.push((directory.name, held));
            }
        }
    }
    Ok(result)
}

fn reap(cache: &File) -> io::Result<()> {
    if let Some(claim) = Claim::load(cache)? {
        claim.clear(cache)?;
    }
    Ok(())
}

struct Location {
    cache: File,
    claim: Claim,
    reap_on_drop: bool,
}

impl Drop for Location {
    fn drop(&mut self) {
        // 一般下载失败立即清理；已经改名时，由接管流程在确认新根落盘后结清。
        if self.reap_on_drop {
            // 析构不能覆盖调用方的原始错误；
            // 未结清的租约留给下一次接管。
            let _ = self.claim.clear(&self.cache);
        }
    }
}

pub(super) struct Stage {
    // 字段按声明顺序析构，先释放下载持有的 inode 锁，再尝试回收。
    pub(super) disk: Disk,
    location: Location,
}

impl Stage {
    pub(super) fn begin(old: &Disk) -> io::Result<Self> {
        let cache = old.cache()?;
        reap(&cache)?;
        let (tree, root) = Directory::allocate_in_cache(&cache)?;
        // 创建第二棵目录之前还没有租约，失败时只能凭第一棵目录的句柄撤销。
        let (scratch, private_cache) = match Directory::allocate_in_cache(&cache) {
            Ok(created) => created,
            Err(e) => {
                remove_held_dir(&cache, tree.name.as_str(), &root)
                    .map_err(|cleanup| io::Error::new(cleanup.kind(), format!("创建私有缓存失败：{e}；撤销暂存目录失败：{cleanup}")))?;
                return Err(e);
            }
        };
        let claim = Claim { tree, scratch };
        let location = Location { cache, claim, reap_on_drop: true };
        let disk = Disk::lock(root, private_cache)?;
        // 同目录原子写入并同步缓存目录；
        // 有了两份 inode 凭据才允许写入候选数据。
        let bytes = serde_json::to_vec(&location.claim)?;
        write_at(&location.cache, OsStr::new(RECORD), |file| file.write_all(&bytes))?;
        Ok(Self { disk, location })
    }

    pub(super) fn publish(mut self, old: &Disk) -> io::Result<Disk> {
        let data = old.data()?;
        let cache = &self.location.cache;
        let tree = &self.location.claim.tree;
        if tree.owned_directory(cache)?.is_none() {
            return Err(invalid("恢复暂存目录已被移动或替换"));
        }
        if !old.named(data)? {
            return Err(invalid("下载期间原资源目录已被移动或替换，请重新检查目录"));
        }
        // rename 对目录的覆盖只接受空目标；
        // 网络请求期间用户新放入的文件也不会被替换。
        renameat(cache, tree.name.as_str(), data, "resource")
            .map_err(|e| io::Error::new(io::Error::from(e).kind(), format!("无法发布恢复目录，请检查原目录是否已还原：{e}")))?;
        self.location.reap_on_drop = false;
        // 两个不同的父目录都要同步；
        // 失败时保留租约，重启接管会补同步并清理。
        data.sync_all()?;
        cache.sync_all()?;
        if !self.disk.named(data)? {
            return Err(invalid("发布后活动资源目录已被替换"));
        }
        Ok(self.disk)
    }
}

#[cfg(test)]
#[test]
fn refuses_empty_root_replaced_during_download() -> io::Result<()> {
    use crate::server::config::Config;
    use std::{env, fs, path::PathBuf, process::Command};

    const HOME: &str = "SSMT4_TEST_RESTORE_HOME";
    if let Some(home) = env::var_os(HOME) {
        let old = Disk::current(Config::for_user()?)?;
        let stage = Stage::begin(&old)?;
        let home = PathBuf::from(home);
        let active = home.join(".SSMT4-Linux/resource");
        let previous = home.join("previous");
        let moved = fs::rename(&active, &previous);
        moved.map_err(|e| io::Error::new(e.kind(), format!("移至 {} 以模拟下载期间换根：{e}", previous.display())))?;
        fs::create_dir(&active)?;
        // 即使替换物同为空目录、rename 本来可以成功，也不能覆盖新 inode。
        let inode = active.metadata()?.ino();
        let failure = stage.publish(&old).err().expect("拒绝覆盖替换目录");
        assert!(failure.to_string().contains("原资源目录已被移动或替换"));
        assert_eq!(active.metadata()?.ino(), inode);
    } else {
        // 使用独立进程的 HOME，不改变其他并行测试的活动布局。
        let home = tempfile::tempdir()?;
        let result = Command::new(env::current_exe()?)
            .args(["--exact", "server::resource_updater::restore::staging::refuses_empty_root_replaced_during_download", "--nocapture"])
            .env("HOME", home.path())
            .env(HOME, home.path())
            .status()?;
        assert!(result.success());
        assert!(home.path().join("previous").is_dir());
        assert_eq!(fs::read_dir(home.path().join(".SSMT4-Linux/cache/resource"))?.count(), 0);
    }
    Ok(())
}
