//! 交付给部署工人的不是路径列表，
//! 而是针对每个普通单链接文件的本进程证明。

use super::{
    Disposition, Frozen, Window,
    frozen::{decode, parent_of},
    invalid,
    manifest::Hash,
};
use crate::server::game_install::progress::Stage;
use crate::server::game_install::progress::{Meter, Report};
use crate::server::{
    download::DownloadManager,
    filesystem::{descriptor, storage_volume},
    task_cache,
};
use rustix::fs::{Mode, OFlags, ResolveFlags, openat2};
use sha2::Digest;
use std::{
    collections::HashSet,
    fs::{self, File},
    io,
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(crate) struct Stamp {
    device: u64,
    inode: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}
impl Stamp {
    // ctime 同时识别等长改写和链接变化，
    // 单独比较 mtime 不足以复用当轮证明。
    pub(crate) fn capture(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        if !m.is_file() || m.nlink() != 1 || m.uid() != rustix::process::geteuid().as_raw() {
            return Err(invalid("成员不是独立的已拥有普通文件"));
        }
        Ok(Self {
            device: m.dev(),
            inode: m.ino(),
            size: m.len(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }

    // 只有从磁盘恢复的印记使用历史卷号；交给本进程的证明仍使用实时设备号。
    pub(in crate::server::game_install) fn restore(self, file: &File) -> io::Result<Option<Self>> {
        let current = Self::capture(file)?;
        let agrees = current == Self { device: current.device, ..self }
            && (current.device == self.device || storage_volume::same_device(file, self.device)?);
        Ok(agrees.then_some(current))
    }
}

// O_PATH 不激活替换进来的 FIFO 或设备；
// 只通过固定 FD 重开已核对的普通文件。
fn pin_member(root: &File, path: &str) -> io::Result<(File, Stamp)> {
    let parent = parent_of(root, path, false)?;
    let leaf = Path::new(path).file_name().ok_or_else(|| invalid("缺少成员名称"))?;
    let scope = ResolveFlags::BENEATH | ResolveFlags::NO_XDEV | ResolveFlags::NO_SYMLINKS;
    let handle = File::from(openat2(&parent, leaf, OFlags::PATH | OFlags::CLOEXEC, Mode::empty(), scope)?);
    let stamp = Stamp::capture(&handle)?;
    let reopened = File::open(descriptor(&handle)).map_err(|e| super::at(path, e))?;
    // /proc/self/fd 指向同一个固定对象；
    // 交付时复用该次 fstat，不额外遍历路径。
    Ok((reopened, stamp))
}

pub(crate) struct Verified {
    frozen: Frozen,
    stamps: Vec<Stamp>,
}

impl Verified {
    pub(super) fn new(frozen: Frozen, stamps: Vec<Stamp>) -> Self {
        Self { frozen, stamps }
    }

    /// 部署借用生成成员证明的同一计划，不重开磁盘或重选发布项。
    pub(crate) fn plan(&self) -> &super::manifest::Plan {
        &self.frozen.plan
    }

    /// 卷与安装器消费者拿到的是可持续读取的 FD，
    /// 移除路径不改变已打开的对象。
    pub(crate) fn open_member(&self, index: usize) -> io::Result<File> {
        self.open_from(&self.frozen.media(false)?, index)
    }

    fn open_from(&self, root: &File, index: usize) -> io::Result<File> {
        let asset = self.frozen.asset(index)?;
        let (file, stamp) = pin_member(root, &asset.path)?;
        if self.stamps.get(index) != Some(&stamp) {
            return Err(invalid("已验成员内容或身份已变"));
        }
        Ok(file)
    }

    // 整树改名不能把未知文件、额外空目录或废弃的暂存附带发布给游戏。
    pub(crate) fn check_tree(&self, root: &File, report: Report<'_>) -> io::Result<()> {
        let mut meter = Meter::start(report, Stage::CheckingMedia, (Some(self.stamps.len()), None));
        let mut dirs = HashSet::new();
        // 每个祖先目录只记一次，
        // 无须为每个成员保留打开的目录描述符。
        for (i, asset) in self.frozen.plan.assets.iter().enumerate() {
            self.open_from(root, i).map_err(|e| super::at(&asset.path, e))?;
            meter.add(1, 0);
            let path = Path::new(&asset.path);
            dirs.extend(path.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()));
        }
        check_names(root, dirs, self.stamps.len())?;
        meter.flush();
        Ok(())
    }
}

fn check_names(root: &File, dirs: HashSet<&Path>, leaves: usize) -> io::Result<()> {
    let mut seen = 0usize;
    let mut todo = vec![PathBuf::new()];
    while let Some(prefix) = todo.pop() {
        let parent = open_directory(root, &prefix)?;
        for entry in fs::read_dir(descriptor(&parent))? {
            let entry = entry?;
            let path = prefix.join(entry.file_name());
            let kind = entry.file_type()?;
            if kind.is_file() {
                seen += 1;
                continue;
            }
            validated_directory(&dirs, kind, &path)?;
            todo.push(path);
        }
    }
    // 所有预期路径都已逐项通过身份校验，
    // 此处再用计数排除额外的普通文件。
    if seen != leaves {
        return Err(invalid("游戏树内文件数量与冻结计划不符"));
    }
    Ok(())
}

fn validated_directory(dirs: &HashSet<&Path>, kind: fs::FileType, path: &Path) -> io::Result<()> {
    if kind.is_dir() && dirs.contains(path) {
        return Ok(());
    }
    Err(super::at(&path.to_string_lossy(), invalid("存在计划外目录、链接或特殊文件")))
}

fn open_directory(root: &File, relative: &Path) -> io::Result<File> {
    let mut current = root.try_clone()?;
    for component in relative.iter() {
        current = task_cache::local_child(&current, component)?;
    }
    Ok(current)
}

impl Window<'_> {
    // 全部下载已发布时，重启宿主仍须重验队列中的介质。
    // 每核对一个成员就检查停止意图。
    pub(super) fn verify_tail(
        &mut self,
        report: Report<'_>,
        (mut progress, mut network): (impl FnMut(u64, u64, (u64, u64)) -> io::Result<()>, super::Meter),
    ) -> io::Result<Disposition> {
        let bytes = self.completed.iter().map(|&i| self.frozen.plan.assets[i].size).sum();
        let mut meter = Meter::start(report, Stage::VerifyingMedia, (Some(self.completed.len()), Some(bytes)));
        while let Some(i) = self.completed.pop_front() {
            let rate = network.network_rate(std::time::Instant::now(), 0);
            progress(self.published, self.frozen.plan.total_size, (rate, 0))?;
            let intent = self.frozen.disposition()?;
            if intent != Disposition::Run {
                return Ok(intent);
            }
            self.settle_one(i)?;
            meter.add(1, self.frozen.plan.assets[i].size);
        }
        meter.flush();
        self.frozen.disposition()
    }
}

pub(super) fn verify_member(manager: &DownloadManager, source: (&Frozen, usize), root: &File) -> io::Result<Stamp> {
    let (frozen, i) = source;
    let asset = &frozen.plan.assets[i];
    let (file, before) = pin_member(root, &asset.path)?;
    if before.size != asset.size {
        return Err(invalid("游戏成员长度不符"));
    }
    if !manager.game_member_proof(frozen, i, &file)? {
        // 跨进程证明只标识已完成的原始 inode；
        // 重新计算官方摘要，不按路径命中缓存。
        verify_checksum(&file, (&asset.hash, before.size), &|| false)?;
    }
    // 末次 fstat 防止将扫描期间的同 inode 写入当作完整证明。
    if before != Stamp::capture(&file)? {
        return Err(invalid("游戏成员在校验期间被更改"));
    }
    Ok(before)
}

pub(in crate::server::game_install) fn verify_checksum(file: &File, (hash, size): (&Hash, u64), stop: &dyn Fn() -> bool) -> io::Result<()> {
    let matches = match hash {
        Hash::Sha256(s) => crate::server::download::hash_span(file, 0..size, stop)? == decode::<32>(s)?,
        Hash::Md5(s) => verify_md5(file, size, stop)? == decode::<16>(s)?,
    };
    if !matches {
        return Err(invalid("游戏成员内容与冻结摘要不符"));
    }
    Ok(())
}

fn verify_md5(file: &File, size: u64, stop: &dyn Fn() -> bool) -> io::Result<[u8; 16]> {
    let mut md5 = md5::Md5::new();
    // 定位读取不改变消费者稍后用于归档读取的共享文件偏移量。
    let mut pos = 0u64;
    let mut buf = [0u8; 64 * 1024];
    while pos < size {
        // 恢复时校验大文件也须响应宿主关闭，不必先读完正文。
        if stop() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "文件摘要校验已中断"));
        }
        let n = (size - pos).min(buf.len() as u64) as usize;
        file.read_exact_at(&mut buf[..n], pos)?;
        md5.update(&buf[..n]);
        pos += n as u64;
    }
    Ok(md5.finalize().into())
}

#[cfg(test)]
pub(crate) fn recheck(manager: &DownloadManager, cache: &Path, id: i64) -> io::Result<Verified> {
    // 默认位置只适用于整树改名前；
    // 已记载改名的恢复使用 recheck_at 固定候选树。
    let frozen = Frozen::load(cache, id)?;
    let media = frozen.media(false)?;
    recheck_at(manager, frozen, (&media, &|_| {}))
}

pub(crate) fn recheck_at(manager: &DownloadManager, frozen: Frozen, (root, report): (&File, Report<'_>)) -> io::Result<Verified> {
    // 保留线性大小的元数据而非每文件一个 FD，
    // 大型清单不受 fd 数量约束。
    let mut meter = Meter::start(report, Stage::VerifyingMedia, (Some(frozen.plan.assets.len()), Some(frozen.plan.total_size)));
    let stamps = frozen
        .plan
        .assets
        .iter()
        .enumerate()
        .map(|(i, asset)| {
            let stamp = verify_member(manager, (&frozen, i), root).map_err(|e| super::at(&asset.path, e))?;
            meter.add(1, asset.size);
            Ok(stamp)
        })
        .collect::<io::Result<Vec<_>>>()?;
    meter.flush();
    let result = Verified::new(frozen, stamps);
    result.check_tree(root, report)?;
    Ok(result)
}
